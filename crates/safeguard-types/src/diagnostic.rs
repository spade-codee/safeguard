//! Diagnostic data types.
//!
//! The verifier produces a flat `Vec<Diagnostic>`. Each diagnostic is
//! self-contained: it carries its source code (SG001..SG013), severity,
//! a human-readable message, one or more labeled spans, optional notes,
//! and — for SG001 only — a [`Suggestion`] with the exact replacement
//! text a reviewer can paste in.
//!
//! The wire format is deliberately not tied to `codespan-reporting`:
//! the CLI renders to a terminal via codespan, but the web dashboard
//! consumes the same `Vec<Diagnostic>` and renders to HTML. Keeping
//! our own type means a future JSON or LSP integration is a
//! `serde::Serialize` impl away, not a rewrite.

use safeguard_parser::Span;

/// The static checks Safeguard performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// Completeness — every state must handle every event the machine
    /// declares, or explicitly mark it `unhandled`.
    SG001,
    /// Reachability — every state must be reachable from `initial`.
    SG002,
    /// Transition target must reference a state declared in this machine.
    SG003,
    /// `requires` clause types must match the sensor's declared type.
    SG004,
    /// Every sensor referenced inside a guard must appear in the
    /// surrounding state's `requires` block.
    SG005,
    /// A state machine must declare exactly one `initial state`.
    SG006,
    /// A state machine must declare at most one `initial state`.
    SG007,
    /// Actuator argument count and types must match the actuator
    /// declaration.
    SG008,
    /// No deadlocks — every state must have a path back to the
    /// initial state.
    SG009,
    /// Every name used in a guard or action must be declared.
    SG010,
    /// Sensors, actuators, machines and the states of a machine must have
    /// unique names.
    SG011,
    /// A handler must not be hidden behind an earlier unconditional handler
    /// for the same event.
    SG012,
    /// Every handler that names an event's parameters must name the same
    /// ones, with the same types.
    SG013,
}

impl ErrorCode {
    /// Stable five-character code string used in diagnostics and tests.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::SG001 => "SG001",
            ErrorCode::SG002 => "SG002",
            ErrorCode::SG003 => "SG003",
            ErrorCode::SG004 => "SG004",
            ErrorCode::SG005 => "SG005",
            ErrorCode::SG006 => "SG006",
            ErrorCode::SG007 => "SG007",
            ErrorCode::SG008 => "SG008",
            ErrorCode::SG009 => "SG009",
            ErrorCode::SG010 => "SG010",
            ErrorCode::SG011 => "SG011",
            ErrorCode::SG012 => "SG012",
            ErrorCode::SG013 => "SG013",
        }
    }
}

/// Severity of a [`Diagnostic`].
///
/// Every check the Safeguard verifier emits is an `Error` — the
/// language has no warnings. `Warning` is reserved for future use
/// (e.g. lint-style hints from a `safeguard check --pedantic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// A correctness violation; the build must fail.
    Error,
    /// Style or maintainability advice; not currently emitted.
    Warning,
}

/// Role of a [`Label`] in a multi-label diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelStyle {
    /// The principal source location for the diagnostic. Most
    /// diagnostics have exactly one primary label.
    Primary,
    /// A related location (e.g. the original declaration when the
    /// primary label is on a duplicate).
    Secondary,
}

/// One labeled source span on a [`Diagnostic`].
#[derive(Debug, Clone)]
pub struct Label {
    /// Whether this label is primary or secondary.
    pub style: LabelStyle,
    /// Byte range in the source file.
    pub span: Span,
    /// Caption displayed beneath the carets.
    pub message: String,
}

/// A diff-style fix suggestion attached to a [`Diagnostic`].
///
/// Only SG001 currently carries a suggestion: the diff-style "add
/// `on Event -> unhandled` to acknowledge this is intentional". The
/// renderer prints `replacement` prefixed with `+` so the suggested
/// addition reads like a unified diff hunk.
#[derive(Debug, Clone)]
pub struct Suggestion {
    /// Span where the suggested code should be inserted. The renderer
    /// uses this to anchor the suggestion in the right source
    /// neighborhood, even though the printed `+ ...` line itself is
    /// just appended after the diagnostic.
    pub span: Span,
    /// Short prose describing what the fix accomplishes ("add an
    /// explicit handler to acknowledge…").
    pub message: String,
    /// The literal source line to insert (without the leading `+`).
    pub replacement: String,
}

/// One diagnostic message from the verifier. Self-contained — the
/// caller doesn't need to know which check produced it.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// Stable code from [`ErrorCode`].
    pub code: ErrorCode,
    /// Severity (currently always [`Severity::Error`]).
    pub severity: Severity,
    /// One-line headline message.
    pub message: String,
    /// Source labels, primary and secondary.
    pub labels: Vec<Label>,
    /// Optional explanatory notes printed below the labels.
    pub notes: Vec<String>,
    /// Optional diff-style fix suggestion.
    pub suggestion: Option<Suggestion>,
}

impl Diagnostic {
    /// Return the span of the first primary label, if any. Used to
    /// sort diagnostics into source order for stable output.
    pub fn primary_span(&self) -> Option<&Span> {
        self.labels
            .iter()
            .find(|l| l.style == LabelStyle::Primary)
            .map(|l| &l.span)
    }
}
