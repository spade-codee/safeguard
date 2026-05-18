//! Snapshot regression tests for all three code generators against the
//! four bundled examples.
//!
//! ## Why snapshot tests at this layer
//!
//! Per-crate tests check structural invariants ("DOT contains four
//! dashed PowerLoss edges", "TLA+ module ends with `====`"). They do
//! not catch a regression that changes, say, the order of conjuncts in
//! a TLA+ action body, or rewrites a C switch case in a subtly
//! different shape that still compiles. Those changes alter what a
//! reviewer reading a diff would see — and for a safety-critical code
//! generator, "the output is the contract".
//!
//! Insta snapshots lock in the user-facing byte sequence. Any
//! regression — intentional or accidental — surfaces as a `.snap.new`
//! file the developer has to review and explicitly accept. That is
//! exactly the review gate the Tesla / SpaceX code-review culture
//! expects on any artefact that ships to firmware integrators.
//!
//! Snapshots live under `tests/snapshots/` and are committed to source.
//!
//! ## What is snapshotted
//!
//! For every example, four artefacts:
//! - `<example>__c_header`  — generated `.h`
//! - `<example>__c_source`  — generated `.c`
//! - `<example>__tla`       — generated `.tla` (TLA+ module)
//! - `<example>__dot`       — generated `.dot` (Graphviz)
//!
//! Total snapshot count: 4 examples × 4 artefacts = 16.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{ir_of, ALL_EXAMPLES};
use safeguard_codegen_c::{render as render_c, CFiles};
use safeguard_codegen_dot::render as render_dot;
use safeguard_codegen_tlaplus::render as render_tla;

/// Run all four backends on every bundled example and assert each
/// rendered artefact against its committed snapshot. A single
/// monolithic test keeps the snapshot review experience coherent — all
/// related snapshots show up in one `cargo insta review` pass.
#[test]
fn every_example_renders_to_expected_artefacts() {
    for (name, src) in ALL_EXAMPLES {
        let ir = ir_of(src);

        let CFiles { header, source } = render_c(&ir);
        let tla = render_tla(&ir);
        let dot = render_dot(&ir);

        insta::assert_snapshot!(format!("{name}__c_header"), header);
        insta::assert_snapshot!(format!("{name}__c_source"), source);
        insta::assert_snapshot!(format!("{name}__tla"),      tla);
        insta::assert_snapshot!(format!("{name}__dot"),      dot);
    }
}
