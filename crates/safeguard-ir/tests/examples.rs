//! IR-level integration tests against the four bundled example
//! programs.
//!
//! These tests pin down the *graph shape* of each example. They are the
//! first place a regression would surface if the IR builder ever
//! silently dropped a state, an event, or a global handler.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use petgraph::algo::tarjan_scc;
use safeguard_ir::{HandlerOrigin, Ir, TransitionTargetRef};
use safeguard_parser::parse;

const TRAFFIC_LIGHT:         &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER:   &str = include_str!("../../../examples/elevator_controller.sg");

fn build(src: &str) -> Ir {
    let program = parse(src).expect("example must parse");
    Ir::from_program(&program)
}

#[test]
fn traffic_light_graph_shape() {
    let ir = build(TRAFFIC_LIGHT);
    let m  = &ir.machines[0];

    assert_eq!(m.graph.node_count(), 3);
    assert_eq!(m.graph.edge_count(), 3); // Red→Green→Yellow→Red
    assert_eq!(m.events.len(),       1); // just "Timer"
    assert!(m.events.contains("Timer"));
    assert_eq!(m.state(m.initial.unwrap()).name.value, "Red");
}

#[test]
fn autopilot_globals_apply_to_every_state() {
    let ir = build(AUTOPILOT_LANE_CHANGE);
    let m  = &ir.machines[0];

    // Four states; every state inherits the global `on PowerLoss -> Idle`
    // because no state declares a local PowerLoss handler.
    assert_eq!(m.graph.node_count(), 4);
    assert_eq!(m.globals.len(),      1);

    let idle_ix = m.state_by_name("Idle").unwrap();
    for ix in m.graph.node_indices() {
        let state = m.state(ix);
        let inherited = state
            .transitions
            .iter()
            .find(|t| t.event.value == "PowerLoss")
            .unwrap_or_else(|| panic!("state {} missing inherited PowerLoss", state.name.value));
        assert_eq!(inherited.origin, HandlerOrigin::Global);
        match &inherited.target {
            TransitionTargetRef::State(target_ix) => assert_eq!(*target_ix, idle_ix),
            other => panic!("inherited PowerLoss target should be Idle, got {other:?}"),
        }
    }
}

#[test]
fn rocket_abort_parses_and_records_unhandled_or_undefined() {
    // Rocket has a *semantic* defect that the verifier catches; the IR
    // must still be built without panicking. (We don't pin the
    // graph-edge count here because the precise shape of the defect is
    // the verifier's concern — what matters at IR level is that the
    // build did not lose nodes.)
    let ir = build(ROCKET_ABORT_SYSTEM);
    let m  = &ir.machines[0];
    assert_eq!(m.graph.node_count(), 5);
    assert!(m.initial.is_some());
}

#[test]
fn elevator_has_an_scc_without_a_path_back_to_idle() {
    // SG009's whole reason for existing. The elevator's DoorClosing /
    // DoorOpen pair forms an SCC with no edge back to Idle.
    let ir = build(ELEVATOR_CONTROLLER);
    let m  = &ir.machines[0];

    assert_eq!(m.graph.node_count(), 6);

    let idle_ix = m.state_by_name("Idle").unwrap();
    let sccs    = tarjan_scc(&m.graph);

    // There must be at least one SCC that (a) does not contain Idle
    // and (b) has no outgoing edge to any node outside itself — that
    // is the deadlock the verifier reports.
    let deadlock = sccs.iter().any(|scc| {
        let in_scc: std::collections::HashSet<_> = scc.iter().copied().collect();
        let contains_idle = in_scc.contains(&idle_ix);
        let escapes = scc.iter().any(|&n| {
            m.graph
                .neighbors(n)
                .any(|nb| !in_scc.contains(&nb))
        });
        !contains_idle && !escapes
    });
    assert!(deadlock, "elevator should expose a trap SCC, got {sccs:?}");
}
