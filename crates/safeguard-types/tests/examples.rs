//! End-to-end verifier tests against the four bundled examples.
//!
//! - `traffic_light.sg` and `autopilot_lane_change.sg` must verify
//!   cleanly: zero diagnostics, all nine checks happy.
//! - `rocket_abort_system.sg` has an SG001 hole (a missing handler in
//!   `Flight`) we deliberately seeded — the test pins that.
//! - `elevator_controller.sg` has an SG009 deadlock SCC we
//!   deliberately seeded — the test pins that.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_ir::Ir;
use safeguard_parser::parse;
use safeguard_types::{verify, Diagnostic, ErrorCode};

const TRAFFIC_LIGHT:         &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER:   &str = include_str!("../../../examples/elevator_controller.sg");

fn diagnose(src: &str) -> Vec<Diagnostic> {
    let program = parse(src).expect("example must parse");
    let ir      = Ir::from_program(&program);
    verify(&ir)
}

fn codes(diags: &[Diagnostic]) -> Vec<ErrorCode> {
    diags.iter().map(|d| d.code).collect()
}

#[test]
fn traffic_light_verifies_cleanly() {
    let diags = diagnose(TRAFFIC_LIGHT);
    assert!(
        diags.is_empty(),
        "traffic_light should be clean, got: {:?}",
        codes(&diags),
    );
}

#[test]
fn autopilot_verifies_cleanly() {
    let diags = diagnose(AUTOPILOT_LANE_CHANGE);
    assert!(
        diags.is_empty(),
        "autopilot should be clean, got: {:?}",
        codes(&diags),
    );
}

#[test]
fn rocket_has_completeness_defect() {
    let diags = diagnose(ROCKET_ABORT_SYSTEM);
    assert!(
        diags.iter().any(|d| d.code == ErrorCode::SG001),
        "rocket should trip SG001 somewhere, got: {:?}",
        codes(&diags),
    );
}

#[test]
fn elevator_has_deadlock_defect() {
    let diags = diagnose(ELEVATOR_CONTROLLER);
    let sg009: Vec<_> = diags
        .iter()
        .filter(|d| d.code == ErrorCode::SG009)
        .collect();
    assert!(
        !sg009.is_empty(),
        "elevator should trip SG009, got: {:?}",
        codes(&diags),
    );
    // The trap should mention DoorClosing or DoorOpen.
    let msg = sg009[0].message.as_str();
    assert!(
        msg.contains("DoorClosing") || msg.contains("DoorOpen"),
        "SG009 message should name the trapped door state, got: {msg}",
    );
}

#[test]
fn diagnostics_sort_into_source_order() {
    // Synthetic: two unrelated defects far apart in source. The
    // verifier should return them ordered by file position.
    let src = r#"
        sensor s: bool

        state_machine A {
            initial state X { on E -> Nonexistent }
        }

        state_machine B {
            initial state Y { on F -> Y }
            state         Z { on F -> Z }
        }
    "#;
    let diags = diagnose(src);
    // Expect SG003 (in A) before SG002 (Z unreachable in B) — they
    // appear in that order in source.
    let positions: Vec<usize> = diags
        .iter()
        .filter_map(|d| d.primary_span().map(|s| s.start))
        .collect();
    let mut sorted = positions.clone();
    sorted.sort();
    assert_eq!(positions, sorted, "diagnostics are not in source order");
}
