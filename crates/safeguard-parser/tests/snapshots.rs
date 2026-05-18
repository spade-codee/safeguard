//! AST snapshot tests for the four bundled example programs.
//!
//! These pin the AST shape of each example via [`insta`]. A change to the
//! parser that alters AST structure will surface here as a snapshot diff,
//! which a reviewer can accept or reject.
//!
//! Span values are filtered out of the snapshots: the AST structure must
//! be invariant under whitespace changes to the example sources, but
//! byte offsets are not. The filter replaces every `N..M` Range debug
//! print with the literal token `[SPAN]`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use safeguard_parser::parse;

const TRAFFIC_LIGHT:         &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER:   &str = include_str!("../../../examples/elevator_controller.sg");

/// Configure insta to strip byte-range spans from the snapshot output so
/// trivial whitespace edits to the source files don't churn the
/// committed snapshots.
fn snapshot_settings() -> insta::Settings {
    let mut s = insta::Settings::clone_current();
    s.add_filter(r"\d+\.\.\d+", "[SPAN]");
    s
}

#[test]
fn ast_traffic_light() {
    let program = parse(TRAFFIC_LIGHT).expect("traffic_light parses cleanly");
    snapshot_settings().bind(|| {
        insta::assert_debug_snapshot!("traffic_light", program);
    });
}

#[test]
fn ast_autopilot_lane_change() {
    let program = parse(AUTOPILOT_LANE_CHANGE).expect("autopilot_lane_change parses cleanly");
    snapshot_settings().bind(|| {
        insta::assert_debug_snapshot!("autopilot_lane_change", program);
    });
}

/// Rocket has a *semantic* defect (a missing `AbortCommand` handler in
/// `Flight`) that the Step 5 verifier catches — but it must still parse
/// cleanly.
#[test]
fn ast_rocket_abort_system() {
    let program = parse(ROCKET_ABORT_SYSTEM).expect("rocket_abort_system parses cleanly");
    snapshot_settings().bind(|| {
        insta::assert_debug_snapshot!("rocket_abort_system", program);
    });
}

/// Elevator has a deadlock SCC that SG009 catches; parsing still succeeds.
#[test]
fn ast_elevator_controller() {
    let program = parse(ELEVATOR_CONTROLLER).expect("elevator_controller parses cleanly");
    snapshot_settings().bind(|| {
        insta::assert_debug_snapshot!("elevator_controller", program);
    });
}

/// Sanity counts derived from the example files — these would fail loudly
/// if the parser silently dropped a state, a handler, or a sensor.
#[test]
fn structure_counts_match_examples() {
    let traffic = parse(TRAFFIC_LIGHT).unwrap();
    assert_eq!(traffic.machines.len(), 1);
    assert_eq!(traffic.machines[0].states.len(), 3);

    let autopilot = parse(AUTOPILOT_LANE_CHANGE).unwrap();
    assert_eq!(autopilot.machines.len(), 1);
    assert_eq!(autopilot.machines[0].states.len(), 4);
    assert_eq!(autopilot.machines[0].globals.len(), 1);
    assert_eq!(autopilot.sensors.len(),   7);
    assert_eq!(autopilot.actuators.len(), 4);

    let rocket = parse(ROCKET_ABORT_SYSTEM).unwrap();
    assert_eq!(rocket.machines[0].states.len(), 5);

    let elevator = parse(ELEVATOR_CONTROLLER).unwrap();
    assert_eq!(elevator.machines[0].states.len(), 6);
}
