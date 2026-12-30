//! Static verifier for Safeguard programs.
//!
//! Given an [`Ir`] produced by `safeguard-ir`, [`verify`] returns the
//! flat list of every diagnostic the nine static checks (SG001..SG009)
//! produce. The verifier never short-circuits: a program with five
//! distinct defects yields five distinct diagnostics in one compiler
//! invocation. Round-tripping is unacceptable in the flight-software
//! workflow this language is built for.
//!
//! ## The nine checks
//!
//! | Code   | Check                                                         |
//! | ------ | ------------------------------------------------------------- |
//! | SG001  | Completeness — every state handles every event                |
//! | SG002  | Reachability — every state reachable from initial             |
//! | SG003  | Transition target names an existing state                     |
//! | SG004  | `requires` clause types match sensor declarations             |
//! | SG005  | Guard sensor reads appear in the surrounding `requires` block |
//! | SG006  | Each machine declares an initial state                        |
//! | SG007  | Each machine declares at most one initial state               |
//! | SG008  | Actuator call argument count and types match the declaration  |
//! | SG009  | No deadlocks — every state has a path back to initial         |
//!
//! ## Rendering
//!
//! For CLI / dashboard output, pass the [`Vec<Diagnostic>`] together
//! with the original source to [`render`] or [`render_ansi`]. Both
//! return formatted strings; the dashboard escapes the plain-text
//! variant into HTML, the CLI prints the ANSI variant straight to a
//! tty.
//!
//! ## Why a separate verifier crate
//!
//! Keeping the verifier out of `safeguard-ir` has two payoffs. First,
//! the IR is reusable: a future linter, an LSP server, or a coverage
//! analyzer all consume the same `Ir` without dragging in the
//! diagnostic machinery they don't need. Second, the verifier can
//! evolve independently — adding SG010, SG011… only ever touches this
//! crate.

mod checks;
mod diagnostic;
mod render;

pub use diagnostic::{Diagnostic, ErrorCode, Label, LabelStyle, Severity, Suggestion};
pub use render::{render, render_ansi};

use safeguard_ir::Ir;

/// Run every SG check against an [`Ir`] and return the full diagnostic
/// list, sorted by primary-label source position.
pub fn verify(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    diags.extend(checks::check_sg001(ir));
    diags.extend(checks::check_sg002(ir));
    diags.extend(checks::check_sg003(ir));
    diags.extend(checks::check_sg004(ir));
    diags.extend(checks::check_sg005(ir));
    diags.extend(checks::check_sg006_sg007(ir));
    diags.extend(checks::check_sg008(ir));
    diags.extend(checks::check_sg009(ir));
    diags.extend(checks::check_sg010(ir));
    diags.extend(checks::check_sg011(ir));
    diags.extend(checks::check_sg012(ir));
    diags.extend(checks::check_sg013(ir));
    // Global handlers are folded into every state, so one mistake inside a
    // `global` block would otherwise be reported once per state.
    let mut seen = std::collections::BTreeSet::new();
    diags.retain(|d| {
        let at = d.primary_span().map(|s| (s.start, s.end));
        seen.insert((d.code.as_str(), at, d.message.clone()))
    });
    // Stable, source-order output makes diff-based regression testing
    // tractable. Diagnostics with no primary label sort to the top.
    diags.sort_by_key(|d| d.primary_span().map(|s| s.start).unwrap_or(0));
    diags
}

/// Return `true` if the diagnostic list contains any [`Severity::Error`]
/// entry. Used by the CLI to decide its exit code.
pub fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| matches!(d.severity, Severity::Error))
}
