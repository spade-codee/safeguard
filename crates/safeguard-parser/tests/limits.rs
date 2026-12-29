//! Oversized guards must give a diagnostic, not overflow the stack.

use safeguard_parser::{parse, ParseError};

fn errors(guard: &str) -> Vec<ParseError> {
    let source = format!(
        "sensor ok: bool\nstate_machine M {{\n  initial state A {{\n    on Go where {guard} -> A\n  }}\n}}\n"
    );
    match parse(&source) {
        Ok(_) => Vec::new(),
        Err(errors) => errors,
    }
}

fn too_complex(guard: &str) -> bool {
    errors(guard)
        .iter()
        .any(|e| matches!(e, ParseError::ExpressionTooComplex { .. }))
}

#[test]
fn oversized_guards_are_reported() {
    let n = 50_000;
    assert!(too_complex(&format!(
        "{}ok{}",
        "(".repeat(n),
        ")".repeat(n)
    )));
    assert!(too_complex(&format!("{}ok", "!".repeat(n))));
    assert!(too_complex(&format!("ok{}", " && ok".repeat(n))));
    assert!(too_complex(&format!("ok{}", " == ok".repeat(n))));
}

#[test]
fn guards_up_to_the_limit_parse() {
    assert!(errors(&format!("ok{}", " && ok".repeat(256))).is_empty());
    assert!(errors(&format!("{}ok{}", "(".repeat(256), ")".repeat(256))).is_empty());
}
