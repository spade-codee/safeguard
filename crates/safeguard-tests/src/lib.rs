//! Workspace-level integration tests for the Safeguard pipeline.
//!
//! This crate has no production code. Cargo requires every package to
//! own at least one build target, so we expose an empty library — the
//! actual tests live under `tests/`:
//!
//! - `tests/backends.rs` — insta snapshots of C / TLA+ / DOT output
//!   for every bundled `.sg` example.
//! - `tests/diagnostics.rs` — insta snapshots of the verifier's
//!   user-facing output for each example.
//! - `tests/pipeline.rs` — cross-cutting invariants the per-crate
//!   test suites cannot check on their own (e.g. "every IR state
//!   appears in every backend's output").
//!
//! Why a separate crate instead of folding these into `safeguard-cli`?
//! Two reasons. First, these tests target the *library API* surface,
//! not the CLI binary; they should pass even if the CLI is removed.
//! Second, `insta` and the heavy fan-out of dev-dependencies stay out
//! of the CLI crate's compile graph for non-test builds.
