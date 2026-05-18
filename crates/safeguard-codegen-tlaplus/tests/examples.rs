//! End-to-end TLA+ rendering against the four bundled examples.
//!
//! These tests guard the user-facing artefact. A regression that breaks
//! the generated `.tla` would silently produce a module TLC refuses to
//! parse, with the failure surfacing only when someone tried to model-
//! check it. Catching it here, in `cargo test`, beats catching it after
//! a clean build.
//!
//! The tests check structural invariants — module header, expected
//! variable lines, presence of the global PowerLoss action across every
//! state, the `Spec` terminator — rather than byte-equality with a
//! checked-in snapshot. A cosmetic tweak to indentation or banner
//! characters should not require regenerating four fixture files.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_codegen_tlaplus::render;
use safeguard_ir::Ir;
use safeguard_parser::parse;

const TRAFFIC_LIGHT:         &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER:   &str = include_str!("../../../examples/elevator_controller.sg");

fn tla_of(src: &str) -> String {
    let program = parse(src).expect("example must parse");
    let ir      = Ir::from_program(&program);
    render(&ir)
}

#[test]
fn traffic_light_module_has_three_states_and_one_bool_sensor() {
    let out = tla_of(TRAFFIC_LIGHT);
    assert!(out.starts_with("---- MODULE Safeguard ----"));
    assert!(out.trim_end().ends_with("===="));
    assert!(out.contains("TrafficLight_States == { \"Red\", \"Green\", \"Yellow\" }"));
    assert!(out.contains("VARIABLE TrafficLight_state"));
    assert!(out.contains("VARIABLE sensor_pedestrian_waiting"));
    assert!(out.contains("TrafficLight_Init == TrafficLight_state = \"Red\""));
    assert!(out.contains("EnvironmentStep =="));
    assert!(out.contains("Spec == Init /\\ [][Next]_Vars"));
    // One action per state for the single Timer event.
    assert!(out.contains("TrafficLight_Red_Timer_0 =="));
    assert!(out.contains("TrafficLight_Green_Timer_0 =="));
    assert!(out.contains("TrafficLight_Yellow_Timer_0 =="));
}

#[test]
fn autopilot_module_folds_powerloss_into_every_state() {
    let out = tla_of(AUTOPILOT_LANE_CHANGE);
    assert!(out.contains("LaneChange_States"));
    assert!(out.contains("LaneChange_Init == LaneChange_state = \"Idle\""));
    // PowerLoss is declared once in `global { ... }`. It must appear as
    // a transition action in every state: Idle, Signalling, Checking,
    // Executing.
    for state in &["Idle", "Signalling", "Checking", "Executing"] {
        let pat = format!("LaneChange_{state}_PowerLoss_");
        assert!(
            out.contains(&pat),
            "expected `{pat}` action for inherited PowerLoss handler",
        );
    }
    // GapClear guard is `blind_spot_clear && gap_sufficient` — both
    // bool sensors. It must translate, not drop.
    assert!(out.contains("sensor_blind_spot_clear"));
    assert!(out.contains("sensor_gap_sufficient"));
    // Several bool sensors → EnvironmentStep is mandatory.
    assert!(out.contains("EnvironmentStep =="));
}

#[test]
fn rocket_module_omits_flight_abort_action() {
    // The rocket example seeds an SG001 hole: state `Flight` has no
    // `AbortCommand` handler. The TLA+ output must reflect that — no
    // `RocketAbort_Flight_AbortCommand_*` action — so a TLC run sees
    // the same gap the static verifier flagged.
    let out = tla_of(ROCKET_ABORT_SYSTEM);
    assert!(out.contains("RocketAbort_States"));
    assert!(out.contains("RocketAbort_Nominal_AbortCommand_"));
    assert!(out.contains("RocketAbort_Countdown_AbortCommand_"));
    assert!(out.contains("RocketAbort_Ignition_AbortCommand_"));
    assert!(
        !out.contains("RocketAbort_Flight_AbortCommand_"),
        "Flight state intentionally lacks AbortCommand handler; \
         emitting a TLA+ action would mask the SG001 finding",
    );
}

#[test]
fn elevator_module_contains_deadlock_scc_actions() {
    let out = tla_of(ELEVATOR_CONTROLLER);
    assert!(out.contains("Elevator_States"));
    // The deadlock SCC is {DoorClosing, DoorOpen}. Both must have at
    // least one outgoing action in the spec — TLC needs the actions to
    // notice the missing path to Idle.
    assert!(out.contains("Elevator_DoorClosing_DoorObstructed_"));
    assert!(out.contains("Elevator_DoorOpen_PassengerLoadComplete_"));
}
