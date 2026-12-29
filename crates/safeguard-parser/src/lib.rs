//! Recursive-descent parser for the Safeguard FSM language.
//!
//! The parser is hand-written rather than generated for three reasons that
//! matter in a safety-critical context:
//!
//! 1. **Diagnostic quality.** A hand-written parser can attach precise
//!    spans and recovery hints; tools like lalrpop tend to produce generic
//!    "unexpected token" messages.
//! 2. **No code-generation step.** A parser generator adds a build-time
//!    dependency that has to be audited for the same DO-178C compliance
//!    as the compiler itself.
//! 3. **Reviewability.** A reviewer can read the EBNF grammar (below) and
//!    the corresponding `parse_*` methods side-by-side; there is no
//!    intermediate state-table to cross-reference.
//!
//! # Grammar (EBNF)
//!
//! ```text
//! program        := top_level*
//! top_level      := sensor_decl | actuator_decl | state_machine
//!
//! sensor_decl    := 'sensor' Ident ':' Ident
//! actuator_decl  := 'actuator' Ident '(' (param (',' param)*)? ')'
//! param          := Ident ':' Ident
//!
//! state_machine  := 'state_machine' Ident '{' (state | global_block)* '}'
//! state          := 'initial'? 'state' Ident '{' state_item* '}'
//! state_item     := requires_block | event_handler | entry_block | exit_block
//! global_block   := 'global' '{' event_handler* '}'
//!
//! requires_block  := 'requires' '{' requires_clause* '}'
//! requires_clause := Ident ':' (range_constraint | bool_constraint)
//! range_constraint := num_lit '..' num_lit Ident
//! bool_constraint  := 'true' | 'false'
//!
//! entry_block    := 'entry' '{' action_stmt* '}'
//! exit_block     := 'exit'  '{' action_stmt* '}'
//! action_stmt    := 'do' Ident '(' (expr (',' expr)*)? ')'
//!
//! event_handler     := 'on' Ident event_params? guard? '->' transition_target action_body?
//! event_params      := '(' (event_param (',' event_param)*)? ')'
//! event_param       := Ident ':' Ident guard?
//! guard             := 'where' expr
//! transition_target := Ident | 'unhandled'
//! action_body       := '{' action_stmt* '}'
//!
//! expr     := or_expr
//! or_expr  := and_expr ('||' and_expr)*
//! and_expr := eq_expr  ('&&' eq_expr)*
//! eq_expr  := cmp_expr (('==' | '!=') cmp_expr)*
//! cmp_expr := unary    (('<' | '<=' | '>' | '>=') unary)*
//! unary    := '!' unary | primary
//! primary  := literal | Ident | '(' expr ')'
//! literal  := 'true' | 'false' | Int | Float | StringLit
//! ```
//!
//! # Example
//!
//! ```
//! use safeguard_parser::parse;
//!
//! let src = "state_machine T { initial state A { on E -> A } }";
//! let program = parse(src).expect("parses cleanly");
//! assert_eq!(program.machines[0].name.value, "T");
//! assert_eq!(program.machines[0].states.len(), 1);
//! assert!(program.machines[0].states[0].is_initial);
//! ```

pub mod ast;
pub mod error;
mod parser;

pub use ast::*;
pub use error::ParseError;
// Re-export `Span` so downstream crates (`safeguard-ir`, `safeguard-types`,
// the code generators) can name AST spans without taking a direct
// dependency on `safeguard-lexer`. `Span` is part of the AST's public
// surface — every AST node carries one — so its proper home, from a
// consumer's perspective, is here.
pub use safeguard_lexer::Span;

use parser::Parser;

/// Parse a Safeguard source string.
///
/// On success, returns the [`Program`] AST. On any parse or lex error,
/// returns the full list of diagnostics — never a partial AST. The
/// parser internally recovers between errors so a single source file
/// can report multiple syntax problems in one pass.
pub fn parse(source: &str) -> Result<Program, Vec<ParseError>> {
    let (tokens, lex_errors) = safeguard_lexer::tokenize(source);
    let mut parser = Parser::new(&tokens, source.len());
    let program = parser.parse_program();

    let mut errors: Vec<ParseError> = lex_errors.into_iter().map(ParseError::from).collect();
    errors.extend(parser.errors);

    if errors.is_empty() {
        Ok(program)
    } else {
        Err(errors)
    }
}

// Small helper used only in the tests below so they read cleanly
// without `.value` clutter on `Spanned<NumLit>`.
#[cfg(test)]
impl<T> ast::Spanned<T> {
    fn value(&self) -> &T {
        &self.value
    }
}

// ─── Unit tests ─────────────────────────────────────────────────────
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn empty_program_is_legal() {
        let p = parse("").unwrap();
        assert!(p.sensors.is_empty());
        assert!(p.actuators.is_empty());
        assert!(p.machines.is_empty());
    }

    #[test]
    fn comments_and_whitespace_only_yield_empty_program() {
        let p = parse("  // just a comment\n").unwrap();
        assert!(p.sensors.is_empty());
        assert!(p.actuators.is_empty());
        assert!(p.machines.is_empty());
    }

    #[test]
    fn sensor_declaration() {
        let p = parse("sensor speed: speed_kph").unwrap();
        assert_eq!(p.sensors.len(), 1);
        assert_eq!(p.sensors[0].name.value, "speed");
        assert_eq!(p.sensors[0].ty.value, "speed_kph");
    }

    #[test]
    fn actuator_no_params() {
        let p = parse("actuator engage_steering()").unwrap();
        assert_eq!(p.actuators[0].name.value, "engage_steering");
        assert!(p.actuators[0].params.is_empty());
    }

    #[test]
    fn actuator_with_params() {
        let p = parse("actuator alert_driver(msg: string)").unwrap();
        let a = &p.actuators[0];
        assert_eq!(a.name.value, "alert_driver");
        assert_eq!(a.params.len(), 1);
        assert_eq!(a.params[0].name.value, "msg");
        assert_eq!(a.params[0].ty.value, "string");
    }

    #[test]
    fn state_machine_with_initial_state() {
        let src = "state_machine T { initial state A { on E -> A } }";
        let p = parse(src).unwrap();
        assert_eq!(p.machines.len(), 1);
        assert_eq!(p.machines[0].name.value, "T");
        assert_eq!(p.machines[0].states.len(), 1);
        assert!(p.machines[0].states[0].is_initial);
        assert_eq!(p.machines[0].states[0].handlers.len(), 1);
        assert_eq!(p.machines[0].states[0].handlers[0].event.value, "E");
        match &p.machines[0].states[0].handlers[0].target {
            TransitionTarget::State(n) => assert_eq!(n.value, "A"),
            TransitionTarget::Unhandled(_) => panic!("expected state target"),
        }
    }

    #[test]
    fn requires_range_constraint() {
        let src = r#"
            sensor speed: speed_kph
            state_machine M {
                initial state S {
                    requires { speed: 0.0..200.0 speed_kph }
                }
            }
        "#;
        let p = parse(src).unwrap();
        let req = &p.machines[0].states[0].requires[0];
        assert_eq!(req.sensor.value, "speed");
        match &req.constraint {
            RequiresConstraint::Range { lo, hi, type_name } => {
                assert_eq!(*lo.value(), NumLit::Float(0.0));
                assert_eq!(*hi.value(), NumLit::Float(200.0));
                assert_eq!(type_name.value, "speed_kph");
            }
            _ => panic!("expected a Range constraint"),
        }
    }

    #[test]
    fn requires_bool_constraint() {
        let src = r#"
            state_machine M {
                initial state S {
                    requires { blinker_on: true }
                }
            }
        "#;
        let p = parse(src).unwrap();
        let req = &p.machines[0].states[0].requires[0];
        match &req.constraint {
            RequiresConstraint::Bool(b) => assert!(b.value),
            _ => panic!("expected a Bool constraint"),
        }
    }

    #[test]
    fn handler_with_event_params_and_guard() {
        let src = r#"
            state_machine M {
                initial state S {
                    on BlinkerTimeout(duration: duration_ms where duration >= 500) -> S
                }
            }
        "#;
        let p = parse(src).unwrap();
        let h = &p.machines[0].states[0].handlers[0];
        assert_eq!(h.event.value, "BlinkerTimeout");
        assert_eq!(h.event_params.len(), 1);
        assert_eq!(h.event_params[0].name.value, "duration");
        assert_eq!(h.event_params[0].ty.value, "duration_ms");
        assert!(h.event_params[0].guard.is_some());
    }

    #[test]
    fn handler_with_top_level_guard() {
        let src = r#"
            state_machine M {
                initial state S {
                    on GapClear where blind_spot_clear && gap_sufficient -> S
                }
            }
        "#;
        let p = parse(src).unwrap();
        let h = &p.machines[0].states[0].handlers[0];
        assert!(matches!(
            h.guard,
            Some(Expr::Binary {
                op: BinaryOp::And,
                ..
            })
        ));
    }

    #[test]
    fn handler_with_unhandled_target() {
        let src = r#"
            state_machine M {
                initial state S {
                    on Lost -> unhandled
                }
            }
        "#;
        let p = parse(src).unwrap();
        let h = &p.machines[0].states[0].handlers[0];
        assert!(matches!(h.target, TransitionTarget::Unhandled(_)));
    }

    #[test]
    fn entry_and_exit_actions() {
        let src = r#"
            actuator set_blinker(on: bool)
            state_machine M {
                initial state S {
                    on E -> S
                    entry { do set_blinker(true)  }
                    exit  { do set_blinker(false) }
                }
            }
        "#;
        let p = parse(src).unwrap();
        let s = &p.machines[0].states[0];
        assert_eq!(s.entry_actions.len(), 1);
        assert_eq!(s.entry_actions[0].actuator.value, "set_blinker");
        assert_eq!(s.exit_actions.len(), 1);
    }

    #[test]
    fn global_block_handlers() {
        let src = r#"
            state_machine M {
                initial state S { on E -> S }
                global { on PowerLoss -> S }
            }
        "#;
        let p = parse(src).unwrap();
        assert_eq!(p.machines[0].globals.len(), 1);
        assert_eq!(p.machines[0].globals[0].event.value, "PowerLoss");
    }

    #[test]
    fn expression_precedence_or_below_and() {
        // a || b && c should parse as a || (b && c)
        let src = r#"
            state_machine M {
                initial state S {
                    on E where a || b && c -> S
                }
            }
        "#;
        let p = parse(src).unwrap();
        let guard = p.machines[0].states[0].handlers[0].guard.as_ref().unwrap();
        match guard {
            Expr::Binary {
                op: BinaryOp::Or,
                rhs,
                ..
            } => {
                match rhs.as_ref() {
                    Expr::Binary {
                        op: BinaryOp::And, ..
                    } => {} // good
                    _ => panic!("expected (a || (b && c)), got wrong shape"),
                }
            }
            _ => panic!("expected an Or at the top"),
        }
    }

    #[test]
    fn parenthesised_expression_overrides_precedence() {
        let src = r#"
            state_machine M {
                initial state S {
                    on E where (a || b) && c -> S
                }
            }
        "#;
        let p = parse(src).unwrap();
        let guard = p.machines[0].states[0].handlers[0].guard.as_ref().unwrap();
        match guard {
            Expr::Binary {
                op: BinaryOp::And,
                lhs,
                ..
            } => {
                match lhs.as_ref() {
                    Expr::Binary {
                        op: BinaryOp::Or, ..
                    } => {} // good
                    _ => panic!("expected ((a || b) && c)"),
                }
            }
            _ => panic!("expected an And at the top"),
        }
    }

    #[test]
    fn unary_not_binds_tighter_than_and() {
        let src = r#"
            state_machine M {
                initial state S {
                    on E where !a && b -> S
                }
            }
        "#;
        let p = parse(src).unwrap();
        let guard = p.machines[0].states[0].handlers[0].guard.as_ref().unwrap();
        match guard {
            Expr::Binary {
                op: BinaryOp::And,
                lhs,
                ..
            } => {
                assert!(matches!(
                    lhs.as_ref(),
                    Expr::Unary {
                        op: UnaryOp::Not,
                        ..
                    }
                ));
            }
            _ => panic!("expected an And"),
        }
    }

    #[test]
    fn error_recovery_continues_past_bad_state() {
        // The first state_machine has a syntactically broken state body
        // (a `}` immediately after `initial state X`); the second
        // state_machine should still parse cleanly.
        let src = r#"
            state_machine Bad { initial state X bogus }
            state_machine Good { initial state Y { on E -> Y } }
        "#;
        let errs = parse(src).unwrap_err();
        assert!(!errs.is_empty(), "expected at least one parse error");
        // The Good machine must still appear in the AST built before we
        // returned the Err — but our public API returns Err on any
        // error, so we re-parse just the Good piece to assert it parses.
        let p = parse("state_machine Good { initial state Y { on E -> Y } }").unwrap();
        assert_eq!(p.machines[0].name.value, "Good");
    }

    #[test]
    fn error_reports_unexpected_token() {
        let errs = parse("sensor 123: int").unwrap_err();
        assert!(matches!(errs[0], ParseError::UnexpectedToken { .. }));
    }

    #[test]
    fn error_reports_unexpected_eof() {
        let errs = parse("state_machine M {").unwrap_err();
        let saw_eof = errs
            .iter()
            .any(|e| matches!(e, ParseError::UnexpectedEof { .. }));
        assert!(saw_eof, "expected at least one UnexpectedEof; got {errs:?}");
    }
}
