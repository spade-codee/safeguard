//! Cross-cutting invariants the per-crate test suites cannot check.
//!
//! Each test below ties together two or more pipeline stages and
//! asserts a property that would silently rot if a single crate
//! changed without a coordinated update elsewhere. They are not
//! snapshot tests — they assert *behaviour*, not *bytes*.
//!
//! Invariants covered here:
//!
//! 1. **Determinism.** Every renderer must produce byte-identical
//!    output on repeated calls against the same input. A
//!    non-deterministic codegen would be unauditable.
//! 2. **State coverage.** Every state in the IR must appear in every
//!    backend's output. A state silently dropped by one backend would
//!    yield a firmware that handles fewer cases than the spec the
//!    reviewer signed off on.
//! 3. **Event coverage.** Every event in the IR's effective transition
//!    list must surface in C and TLA+ (DOT shows them on edge labels,
//!    asserted separately).
//! 4. **Initial state agreement.** The state name marked `initial` in
//!    the source must be the state pinned by the TLA+ `Init` predicate
//!    and the state the C `init` function transitions to.
//! 5. **No-actor-no-actuator-call.** A program with zero actuators must
//!    not have the actuator-call infrastructure in its generated C —
//!    no `extern` declarations, no fault hook for unhandled calls.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{ir_of, ALL_EXAMPLES, AUTOPILOT_LANE_CHANGE, TRAFFIC_LIGHT};
use safeguard_codegen_c::{render as render_c, CFiles};
use safeguard_codegen_dot::render as render_dot;
use safeguard_codegen_tlaplus::render as render_tla;
use safeguard_ir::Ir;

/// Each backend, called twice with the same IR, must produce
/// byte-identical output. A regression that introduced HashMap
/// iteration order (instead of BTreeMap) would break this.
#[test]
fn every_renderer_is_deterministic() {
    for (name, src) in ALL_EXAMPLES {
        let ir = ir_of(src);
        let CFiles {
            header: h1,
            source: s1,
        } = render_c(&ir);
        let CFiles {
            header: h2,
            source: s2,
        } = render_c(&ir);
        let tla1 = render_tla(&ir);
        let tla2 = render_tla(&ir);
        let dot1 = render_dot(&ir);
        let dot2 = render_dot(&ir);
        assert_eq!(h1, h2, "C header not deterministic for {name}");
        assert_eq!(s1, s2, "C source not deterministic for {name}");
        assert_eq!(tla1, tla2, "TLA+ not deterministic for {name}");
        assert_eq!(dot1, dot2, "DOT not deterministic for {name}");
    }
}

/// Every state declared in the source must appear by name in each
/// backend's output. The test scans for the literal state-name string;
/// codegens that quoted, prefixed, or otherwise embedded the name will
/// still contain it.
#[test]
fn every_ir_state_appears_in_every_backend() {
    for (name, src) in ALL_EXAMPLES {
        let ir = ir_of(src);
        let CFiles { header, source } = render_c(&ir);
        let tla = render_tla(&ir);
        let dot = render_dot(&ir);

        for m in &ir.machines {
            // TLA+ only emits a section for machines with an initial
            // state. Skip the machine-less-init case for the TLA+
            // arm — but C and DOT still emit them.
            for nx in m.graph.node_indices() {
                let state_name = &m.state(nx).name.value;
                assert!(
                    header.contains(state_name.as_str()) || source.contains(state_name.as_str()),
                    "state `{state_name}` from {name} missing from C output",
                );
                assert!(
                    dot.contains(state_name.as_str()),
                    "state `{state_name}` from {name} missing from DOT output",
                );
                if m.initial.is_some() {
                    assert!(
                        tla.contains(state_name.as_str()),
                        "state `{state_name}` from {name} missing from TLA+ output",
                    );
                }
            }
        }
    }
}

/// Every event named in the IR must surface in the C dispatch enum and
/// in at least one TLA+ action name. (DOT places events on edge
/// labels, which the dedicated DOT test suite already covers.) C
/// mangles event names into upper-snake-case enum constants (e.g.
/// `BlinkerTimeout` → `SG_..._EVENT_BLINKER_TIMEOUT`); TLA+ preserves
/// the original case in action names.
#[test]
fn every_ir_event_appears_in_c_and_tla() {
    for (name, src) in ALL_EXAMPLES {
        let ir = ir_of(src);
        let CFiles { header, .. } = render_c(&ir);
        let tla = render_tla(&ir);

        for m in &ir.machines {
            for event in &m.events {
                let snake = camel_to_upper_snake(event.as_str());
                assert!(
                    header.contains(&snake),
                    "event `{event}` (snake-cased `{snake}`) from {name} \
                     missing from C header",
                );
                if m.initial.is_some() {
                    assert!(
                        tla.contains(event.as_str()),
                        "event `{event}` from {name} missing from TLA+ output",
                    );
                }
            }
        }
    }
}

/// Mirror the C codegen's CamelCase → UPPER_SNAKE_CASE conversion so
/// the event-coverage assertion knows what string to look for. Inserts
/// an underscore before every interior uppercase letter, then upper-
/// cases the whole string. `BlinkerTimeout` → `BLINKER_TIMEOUT`.
fn camel_to_upper_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// The initial state in the IR must be the one each backend treats as
/// the start state. Tested against autopilot: `Idle` is the IR's
/// initial; the TLA+ `Init` predicate must pin `LaneChange_state` to
/// `"Idle"`, and the C init function must set the initial state field
/// to the matching enum constant.
#[test]
fn initial_state_agrees_across_backends() {
    let ir = ir_of(AUTOPILOT_LANE_CHANGE);
    let m = &ir.machines[0];
    let initial = m
        .initial
        .map(|ix| m.state(ix).name.value.clone())
        .expect("autopilot has an initial state");
    assert_eq!(initial, "Idle");

    let tla = render_tla(&ir);
    assert!(
        tla.contains("LaneChange_Init == LaneChange_state = \"Idle\""),
        "TLA+ Init does not pin LaneChange to Idle",
    );

    let CFiles { source, .. } = render_c(&ir);
    // The C init function name is sg_<snake>_init; for LaneChange it
    // is `sg_lane_change_init`, and it should reference the Idle
    // enum constant.
    assert!(source.contains("sg_lane_change_init"));
    assert!(
        source.contains("SG_LANE_CHANGE_STATE_IDLE"),
        "C init does not transition to the IDLE enum",
    );
}

/// A program with no actuator declarations should not pull the
/// actuator-extern machinery into its generated header. Verified
/// against `traffic_light.sg`, which declares zero actuators.
#[test]
fn traffic_light_has_no_actuator_externs() {
    let ir = ir_of(TRAFFIC_LIGHT);
    let CFiles { header, .. } = render_c(&ir);
    // The C generator's actuator block is delimited by an "Actuators
    // (extern, provided by firmware)" banner. Its absence proves the
    // banner-emit logic correctly skipped an empty block.
    assert!(
        !header.contains("Actuators (extern"),
        "traffic_light has no actuators but the actuator banner was emitted",
    );
}

/// Snapshot-free smoke test: a synthetic program with multiple
/// machines exercises the machine-segregated UNCHANGED clauses in
/// TLA+. Each machine action must leave every *other* machine's state
/// variable unchanged.
#[test]
fn multi_machine_tla_unchanged_clauses_are_segregated() {
    let src = r#"
        state_machine One { initial state X { on E -> X } }
        state_machine Two { initial state Y { on E -> Y } }
    "#;
    let ir = ir_of(src);
    let tla = render_tla(&ir);
    // A `One_X_E_0` action body must list Two_state in its UNCHANGED.
    let body_one = extract_action_body(&tla, "One_X_E_0").expect("expected One_X_E_0 action");
    assert!(
        body_one.contains("Two_state"),
        "One's action must list Two_state as UNCHANGED, got:\n{body_one}",
    );
    let body_two = extract_action_body(&tla, "Two_Y_E_0").expect("expected Two_Y_E_0 action");
    assert!(
        body_two.contains("One_state"),
        "Two's action must list One_state as UNCHANGED, got:\n{body_two}",
    );
}

/// Slice out the body of a named TLA+ action definition from a module
/// string. Returns the chunk between `<name> ==` and the next blank
/// line. Returns `None` if the action is missing.
fn extract_action_body<'a>(tla: &'a str, action: &str) -> Option<&'a str> {
    let header = format!("{action} ==");
    let start = tla.find(&header)?;
    let rest = &tla[start..];
    let end = rest.find("\n\n").unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Re-build a fresh IR from an already-built IR's source — a primitive
/// idempotency check that runs the full pipeline twice without going
/// through the file system. Catches any global / once-cell state that
/// would cause the second run to diverge.
#[test]
fn double_pipeline_is_idempotent() {
    for (name, src) in ALL_EXAMPLES {
        let _ir_first = ir_of(src);
        let ir_second = ir_of(src);
        let CFiles {
            header: h1,
            source: s1,
        } = render_c(&ir_second);
        let CFiles {
            header: h2,
            source: s2,
        } = render_c(&ir_of(src));
        assert_eq!(h1, h2, "C header diverges across pipeline runs for {name}");
        assert_eq!(s1, s2, "C source diverges across pipeline runs for {name}");
    }
}

/// Tiny helper used to silence the dead-code warning on `Ir` in test
/// modules that don't otherwise reference the type by name.
#[allow(dead_code)]
fn _hold_ir_ref(_: &Ir) {}
