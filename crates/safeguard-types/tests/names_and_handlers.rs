//! SG010 to SG013, and the failure paths in SG001 and SG009.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_ir::Ir;
use safeguard_types::{verify, Diagnostic};

fn check(source: &str) -> Vec<Diagnostic> {
    verify(&Ir::from_program(
        &safeguard_parser::parse(source).expect("parses"),
    ))
}

fn codes(source: &str) -> Vec<&'static str> {
    check(source).iter().map(|d| d.code.as_str()).collect()
}

#[test]
fn misspelled_names_are_reported_with_a_suggestion() {
    let diags = check(
        "sensor door_closed: bool
         actuator open()
         state_machine M {
           initial state A { on Go where door_clsoed -> A { do opne() } }
         }",
    );
    assert_eq!(diags.len(), 2);
    for (d, name) in diags.iter().zip(["door_closed", "open"]) {
        assert_eq!(d.code.as_str(), "SG010");
        assert_eq!(d.notes, [format!("did you mean `{name}`?")]);
    }
}

#[test]
fn entry_actions_cannot_read_event_parameters() {
    let source = "actuator set(x: pct)
         state_machine M {
           initial state A { on Go(x: pct) -> A { do set(x) } entry { do set(x) } }
         }";
    assert_eq!(codes(source), ["SG010"]);
}

#[test]
fn a_mistake_in_a_global_handler_is_reported_once() {
    let source = "state_machine M {
           initial state A { on Go -> B }
           state B { on Back -> A }
           global { on Reset where nope -> A }
         }";
    assert_eq!(codes(source), ["SG010"]);
}

#[test]
fn duplicate_declarations_are_reported() {
    let source = "sensor s: bool
         sensor s: bool
         actuator a()
         actuator a()
         state_machine M { initial state A { on Go -> A } }
         state_machine M { initial state A { on Go -> A } }";
    assert_eq!(codes(source), ["SG011", "SG011", "SG011"]);
    let states = "state_machine M { initial state A { on Go -> A } state A { on Go -> A } }";
    assert!(codes(states).contains(&"SG011"));
}

#[test]
fn a_handler_below_an_unguarded_one_is_dead() {
    let program = |first: &str, second: &str| {
        format!(
            "sensor hot: bool
             state_machine M {{
               initial state A {{ requires {{ hot: true }} {first} {second} }}
             }}"
        )
    };
    let (plain, guarded) = ("on Go -> A", "on Go where hot -> A");
    assert_eq!(codes(&program(plain, guarded)), ["SG012"]);
    assert!(codes(&program(guarded, plain)).is_empty());
    let by_param = "on Go(n: pct where n > 5) -> A";
    assert!(codes(&program(by_param, plain)).is_empty());
}

#[test]
fn an_event_has_one_set_of_parameters() {
    let program = |second: &str| {
        format!(
            "state_machine M {{
               initial state A {{ on Go(n: pct) -> B }}
               state B {{ on Go{second} -> A }}
             }}"
        )
    };
    assert_eq!(codes(&program("(n: volts)")), ["SG013"]);
    assert_eq!(codes(&program("(m: pct)")), ["SG013"]);
    assert!(codes(&program("(n: pct)")).is_empty());
    assert!(codes(&program("")).is_empty());
}

#[test]
fn deadlocks_show_the_shortest_way_in() {
    let diags = check(
        "state_machine M {
           initial state A { on Long -> B  on Short -> C }
           state B { on Next -> C }
           state C { on Stay -> C }
         }",
    );
    let deadlock = diags.iter().find(|d| d.code.as_str() == "SG009").unwrap();
    assert!(deadlock
        .notes
        .contains(&"to see it happen: A --Short--> C".to_string()));
}
