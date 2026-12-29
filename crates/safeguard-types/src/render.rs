//! Diagnostic rendering via `codespan-reporting`.
//!
//! Two entry points:
//!
//! - [`render`] returns a plain `String` (no ANSI). The web dashboard
//!   uses this and then escapes the string into HTML.
//! - [`render_ansi`] returns a `String` with ANSI escape codes embedded.
//!   The CLI uses this when stdout is a tty.
//!
//! Both go through the same code path; only the underlying writer
//! changes. The diff-style suggestion line on SG001 is appended after
//! the codespan-rendered diagnostic — codespan has no first-class
//! concept of a fix suggestion, so we render it ourselves with a
//! leading `+` to evoke a unified diff hunk.

#![allow(clippy::unwrap_used)]
// `unwrap_used` is allowed in this module only: every `unwrap` is on
// an `std::io::Write` to a `Vec<u8>` or `Ansi<Vec<u8>>`, both of which
// are infallible by the contract of the standard library. Propagating
// these "errors" upward would clutter every caller for a case that
// cannot occur.

use std::io::Write;

use codespan_reporting::diagnostic::{
    Diagnostic as CDiag, Label as CLabel, LabelStyle as CLabelStyle, Severity as CSeverity,
};
use codespan_reporting::files::SimpleFiles;
use codespan_reporting::term::termcolor::{Ansi, NoColor};
use codespan_reporting::term::{self, Config};

use crate::diagnostic::{Diagnostic, LabelStyle, Severity, Suggestion};

/// Render diagnostics as plain text (no ANSI escapes).
pub fn render(diags: &[Diagnostic], source_name: &str, source: &str) -> String {
    let mut buf: NoColor<Vec<u8>> = NoColor::new(Vec::new());
    emit_all(diags, source_name, source, &mut buf);
    String::from_utf8(buf.into_inner()).unwrap_or_else(|e| {
        format!(
            "[render: non-UTF-8 output ({} bytes)]",
            e.into_bytes().len()
        )
    })
}

/// Render diagnostics with ANSI color escapes. Intended for terminal
/// output where the CLI has already detected a tty.
pub fn render_ansi(diags: &[Diagnostic], source_name: &str, source: &str) -> String {
    let mut buf: Ansi<Vec<u8>> = Ansi::new(Vec::new());
    emit_all(diags, source_name, source, &mut buf);
    String::from_utf8(buf.into_inner()).unwrap_or_else(|e| {
        format!(
            "[render: non-UTF-8 output ({} bytes)]",
            e.into_bytes().len()
        )
    })
}

/// Inner emit loop shared by both public entry points. Generic over
/// the writer so the no-color and ANSI cases share one body.
fn emit_all<W: term::termcolor::WriteColor>(
    diags: &[Diagnostic],
    source_name: &str,
    source: &str,
    out: &mut W,
) {
    let mut files = SimpleFiles::new();
    let file_id = files.add(source_name.to_string(), source.to_string());
    let config = Config::default();
    for diag in diags {
        let cdiag = to_codespan(diag, file_id);
        // `term::emit` only fails on the underlying writer; for the
        // in-memory buffers we use here, that cannot happen.
        let _ = term::emit(out, &config, &files, &cdiag);
        if let Some(s) = &diag.suggestion {
            write_suggestion(out, s);
        }
    }
}

/// Convert one of our [`Diagnostic`]s to codespan-reporting's
/// equivalent. The conversion is direct; codespan has no concept of
/// our [`Suggestion`] so that is handled separately by
/// [`write_suggestion`].
fn to_codespan(d: &Diagnostic, file_id: usize) -> CDiag<usize> {
    let severity = match d.severity {
        Severity::Error => CSeverity::Error,
        Severity::Warning => CSeverity::Warning,
    };
    let mut cdiag = CDiag::new(severity)
        .with_code(d.code.as_str())
        .with_message(&d.message);
    let labels: Vec<CLabel<usize>> = d
        .labels
        .iter()
        .map(|l| {
            let cstyle = match l.style {
                LabelStyle::Primary => CLabelStyle::Primary,
                LabelStyle::Secondary => CLabelStyle::Secondary,
            };
            CLabel::new(cstyle, file_id, l.span.clone()).with_message(&l.message)
        })
        .collect();
    cdiag = cdiag.with_labels(labels);
    if !d.notes.is_empty() {
        cdiag = cdiag.with_notes(d.notes.clone());
    }
    cdiag
}

/// Write a diff-style fix suggestion beneath a diagnostic.
fn write_suggestion<W: Write>(out: &mut W, s: &Suggestion) {
    let _ = writeln!(out, "  help: {}", s.message);
    let _ = writeln!(out, "       + {}", s.replacement);
}
