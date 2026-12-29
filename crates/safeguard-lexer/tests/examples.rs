//! End-to-end lexer tests against the four bundled example programs.
//!
//! These deliberately live in `tests/` rather than `src/` so they
//! exercise the crate the way a downstream consumer (the parser, the
//! CLI) does — through the public API alone.
//!
//! The examples include two programs with intentional *semantic* defects
//! (the rocket example's missing handler, the elevator's deadlock SCC).
//! Those defects are caught by the Step 5 verifier, not by the lexer —
//! at this layer the files must lex cleanly.

use safeguard_lexer::{tokenize, Token};

const TRAFFIC_LIGHT: &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM: &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER: &str = include_str!("../../../examples/elevator_controller.sg");

/// Every example file must lex without errors. Semantic problems are
/// caught later in the pipeline.
#[test]
fn all_examples_lex_without_errors() {
    for (name, source) in [
        ("traffic_light.sg", TRAFFIC_LIGHT),
        ("autopilot_lane_change.sg", AUTOPILOT_LANE_CHANGE),
        ("rocket_abort_system.sg", ROCKET_ABORT_SYSTEM),
        ("elevator_controller.sg", ELEVATOR_CONTROLLER),
    ] {
        let (toks, errs) = tokenize(source);
        assert!(errs.is_empty(), "{name} produced lex errors: {errs:?}");
        assert!(!toks.is_empty(), "{name} produced no tokens");
    }
}

/// Traffic light is small enough to assert a token-by-token prefix
/// against — catches accidental changes to whitespace or comment handling.
#[test]
fn traffic_light_prefix_matches_expected_tokens() {
    let (toks, _) = tokenize(TRAFFIC_LIGHT);
    let kinds: Vec<&Token> = toks.iter().map(|t| &t.token).take(8).collect();
    assert_eq!(
        kinds,
        vec![
            &Token::Sensor,
            &Token::Ident("pedestrian_waiting".into()),
            &Token::Colon,
            &Token::Ident("bool".into()),
            &Token::StateMachine,
            &Token::Ident("TrafficLight".into()),
            &Token::LBrace,
            &Token::Initial,
        ]
    );
}

/// The autopilot example is the most syntactically dense of the four —
/// nested braces, range literals, string literals, guards. Asserting a
/// non-trivial token floor guards against accidental skip-rule changes
/// that would silently drop tokens.
#[test]
fn autopilot_token_count_is_substantial() {
    let (toks, _) = tokenize(AUTOPILOT_LANE_CHANGE);
    assert!(
        toks.len() > 200,
        "autopilot example should produce >200 tokens, got {}",
        toks.len()
    );
}

/// Range literal must lex as Float, DotDot, Float — this is the case
/// the language spec calls out as the headline tokenizer correctness
/// requirement.
#[test]
fn range_literals_appear_in_autopilot() {
    let (toks, _) = tokenize(AUTOPILOT_LANE_CHANGE);
    let mut saw_float_range = false;
    for window in toks.windows(3) {
        if matches!(window[0].token, Token::Float(_))
            && window[1].token == Token::DotDot
            && matches!(window[2].token, Token::Float(_))
        {
            saw_float_range = true;
            break;
        }
    }
    assert!(
        saw_float_range,
        "expected at least one Float..Float range in autopilot example"
    );
}
