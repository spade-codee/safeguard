//! End-to-end DOT rendering against the four bundled examples.
//!
//! These tests guard the user-facing artefact: if we shipped a binary
//! that emitted malformed DOT for `examples/*.sg`, every downstream
//! consumer (Graphviz on the CLI, `@hpcc-js/wasm` in the dashboard)
//! would fail in lockstep. The tests check structural invariants —
//! cluster names, expected state counts, dashed-edge presence — rather
//! than whole-file byte equality, so a future cosmetic tweak to colors
//! or fonts does not force a snapshot bump.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_codegen_dot::render;
use safeguard_ir::Ir;
use safeguard_parser::parse;

const TRAFFIC_LIGHT:         &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../examples/autopilot_lane_change.sg");
const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../examples/rocket_abort_system.sg");
const ELEVATOR_CONTROLLER:   &str = include_str!("../../../examples/elevator_controller.sg");

fn dot_of(src: &str) -> String {
    let program = parse(src).expect("example must parse");
    let ir      = Ir::from_program(&program);
    render(&ir)
}

#[test]
fn traffic_light_renders_three_states_one_cluster() {
    let out = dot_of(TRAFFIC_LIGHT);
    assert!(out.starts_with("digraph Safeguard {"));
    assert!(out.contains("subgraph cluster_m0"));
    assert!(out.contains("label = \"TrafficLight\""));
    // Three states.
    let nodes = out.matches("shape=circle").count()
        + out.matches("shape=doublecircle").count();
    assert_eq!(nodes, 3);
    // Initial pseudostate present.
    assert!(out.contains("m0__start"));
}

#[test]
fn autopilot_globals_render_as_dashed_edges() {
    let out = dot_of(AUTOPILOT_LANE_CHANGE);
    // The machine has one global handler (PowerLoss). It is folded
    // into all four states, so we expect four dashed PowerLoss edges.
    let dashed_powerloss = out
        .matches("label=\"PowerLoss\", style=dashed")
        .count();
    assert_eq!(
        dashed_powerloss, 4,
        "expected 4 inherited PowerLoss edges, got {dashed_powerloss}",
    );
    assert!(out.contains("label = \"LaneChange\""));
}

#[test]
fn rocket_renders_without_panicking() {
    // The rocket example has a seeded SG001 hole, but the renderer is
    // total — it should produce valid DOT regardless.
    let out = dot_of(ROCKET_ABORT_SYSTEM);
    assert!(out.starts_with("digraph Safeguard {"));
    assert!(out.contains("subgraph cluster_m0"));
}

#[test]
fn elevator_renders_door_states() {
    let out = dot_of(ELEVATOR_CONTROLLER);
    assert!(out.contains("label=\"DoorOpen\"")  || out.contains("label=\"DoorOpening\""));
    assert!(out.contains("label=\"DoorClosing\""));
}
