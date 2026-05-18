//! Fuzz target: tokenise arbitrary byte strings.
//!
//! The property under test is "the lexer never panics on any UTF-8
//! input". That is the strongest invariant we can establish without
//! co-implementing the grammar — any panic here would mean a malformed
//! `.sg` file crashes the compiler instead of producing a diagnostic.
//!
//! We deliberately exit early on non-UTF-8 byte sequences. The lexer's
//! public API takes `&str`, so an invalid-UTF-8 path is impossible by
//! construction and not worth burning fuzz cycles on.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(source) = std::str::from_utf8(data) {
        let _ = safeguard_lexer::tokenize(source);
    }
});
