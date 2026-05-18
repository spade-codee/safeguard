//! Shared helpers for the integration test files.
//!
//! Each `tests/*.rs` file is a separate cargo target; declaring
//! `mod common;` at the top of those files makes the helpers below
//! available without duplication. Cargo recognises the `common/`
//! subdirectory as a non-test module by convention.

#![allow(dead_code)]   // each test file uses only a subset of helpers
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_ir::Ir;
use safeguard_parser::parse;

/// Parse a Safeguard source string and build its IR. Panics on parse
/// error — the bundled examples are checked in at known-good state, so
/// a parse failure means the test fixture itself is broken.
pub(crate) fn ir_of(src: &str) -> Ir {
    let program = parse(src).expect("example must parse");
    Ir::from_program(&program)
}

/// The four bundled examples, each loaded at compile time. Two are
/// known-good (`traffic_light`, `autopilot_lane_change`) and two seed
/// deliberate defects the verifier must catch (`rocket_abort_system`
/// trips SG001, `elevator_controller` trips SG009).
pub(crate) const TRAFFIC_LIGHT:         &str = include_str!("../../../../examples/traffic_light.sg");
pub(crate) const AUTOPILOT_LANE_CHANGE: &str = include_str!("../../../../examples/autopilot_lane_change.sg");
pub(crate) const ROCKET_ABORT_SYSTEM:   &str = include_str!("../../../../examples/rocket_abort_system.sg");
pub(crate) const ELEVATOR_CONTROLLER:   &str = include_str!("../../../../examples/elevator_controller.sg");

/// `(filename, source)` pairs for tests that iterate over every example.
pub(crate) const ALL_EXAMPLES: &[(&str, &str)] = &[
    ("traffic_light",         TRAFFIC_LIGHT),
    ("autopilot_lane_change", AUTOPILOT_LANE_CHANGE),
    ("rocket_abort_system",   ROCKET_ABORT_SYSTEM),
    ("elevator_controller",   ELEVATOR_CONTROLLER),
];
