//! Shared helpers for the integration test files.
//!
//! Each `tests/*.rs` file is a separate cargo target; declaring
//! `mod common;` at the top of those files makes the helpers below
//! available without duplication. Cargo recognises the `common/`
//! subdirectory as a non-test module by convention.

#![allow(dead_code)] // each test file uses only a subset of helpers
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
pub(crate) const TRAFFIC_LIGHT: &str = include_str!("../../../../examples/traffic_light.sg");
pub(crate) const AUTOPILOT_LANE_CHANGE: &str =
    include_str!("../../../../examples/autopilot_lane_change.sg");
pub(crate) const ROCKET_ABORT_SYSTEM: &str =
    include_str!("../../../../examples/rocket_abort_system.sg");
pub(crate) const ELEVATOR_CONTROLLER: &str =
    include_str!("../../../../examples/elevator_controller.sg");

/// `(filename, source)` pairs for tests that iterate over every example.
pub(crate) const ALL_EXAMPLES: &[(&str, &str)] = &[
    ("traffic_light", TRAFFIC_LIGHT),
    ("autopilot_lane_change", AUTOPILOT_LANE_CHANGE),
    ("rocket_abort_system", ROCKET_ABORT_SYSTEM),
    ("elevator_controller", ELEVATOR_CONTROLLER),
];

/// Small deterministic generator, so a failure is reproducible.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    /// A number from 0 up to, but not including, `n`.
    pub(crate) fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }

    /// A random sensor or parameter value of type `ty`, as source text.
    pub(crate) fn value(&mut self, ty: &str) -> String {
        if ty == "bool" {
            ["true", "false"][self.below(2)].to_string()
        } else {
            [0, 5, 10, 11, 20, 49, 50, 80, 499, 500, 600][self.below(11)].to_string()
        }
    }
}
