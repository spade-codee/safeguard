//! Snapshot regression tests for the verifier's user-facing output.
//!
//! The codespan-rendered diagnostic text is *the* product. A user who
//! breaks an example expects to see the same span underlines, the same
//! help text, and the same diff-style fix suggestion next month as
//! today. These snapshots lock that contract in.
//!
//! Both clean examples (`traffic_light`, `autopilot_lane_change`) and
//! deliberately-broken ones (`rocket_abort_system` for SG001 +
//! `elevator_controller` for SG009) are snapshotted. The clean
//! snapshots are intentionally empty — that empty file is itself the
//! assertion: "this example must remain clean under every refactor".

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{ir_of, ALL_EXAMPLES};
use safeguard_types::{render, verify};

#[test]
fn every_example_diagnostic_output_is_stable() {
    for (name, src) in ALL_EXAMPLES {
        let ir       = ir_of(src);
        let diags    = verify(&ir);
        // Plain-text (no ANSI) so the .snap file stays readable in a
        // text editor and diffable in code review.
        let rendered = render(&diags, &format!("{name}.sg"), src);
        insta::assert_snapshot!(format!("{name}__diagnostics"), rendered);
    }
}
