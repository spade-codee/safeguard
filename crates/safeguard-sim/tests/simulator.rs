//! Simulator behaviour that the comparison with C does not cover: scripts,
//! bad input and `requires` reporting.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use safeguard_ir::Ir;
use safeguard_sim::{Command, Outcome, SimError, Simulator};

const SOURCE: &str = "
sensor speed: kph
sensor ready: bool
actuator say(text: string)
state_machine M {
  initial state A {
    requires { ready: true }
    on Go(n: ms where n >= 500) -> B { do say(\"hi\") }
  }
  state B { requires { speed: 10..20 kph } on Back -> A  on Skip -> unhandled }
}
state_machine Broken { state X { on E -> X } }
";

fn ir() -> Ir {
    Ir::from_program(&safeguard_parser::parse(SOURCE).expect("parses"))
}

fn run(script: &str) -> Result<Vec<(Outcome, String)>, SimError> {
    let ir = ir();
    let mut sim = Simulator::new(&ir, None)?;
    let mut out = Vec::new();
    for c in Command::parse_script(script)? {
        if let Some(step) = sim.run(&c)? {
            out.push((step.outcome, step.to));
        }
    }
    Ok(out)
}

#[test]
fn scripts_accept_every_separator_and_comments() {
    let steps = run("speed=15, Go( n = 500 ); Skip # comment Go\nBack Go(499)").unwrap();
    let expected = [
        (Outcome::Moved, "B"),
        (Outcome::Ignored, "B"),
        (Outcome::Moved, "A"),
        (Outcome::GuardsFailed, "A"),
    ];
    assert_eq!(steps, expected.map(|(o, s)| (o, s.to_string())));
}

#[test]
fn bad_input_is_explained() {
    for (script, message) in [
        (
            "Fly",
            "machine `M` has no event `Fly` (it has: Back, Go, Skip)",
        ),
        ("Go", "event `Go` takes (n: ms)"),
        ("Go(m=5)", "event `Go` takes (n: ms)"),
        ("Back(1)", "event `Back` takes no parameters"),
        ("Go(soon)", "`soon` is not a valid `ms` for `n`"),
        ("ready=1", "`1` is not a valid `bool` for `ready`"),
        ("speed=nan", "`nan` is not a valid `kph` for `speed`"),
        ("height=3", "no sensor named `height`"),
        (
            "Go(5",
            "cannot read `Go(5`: use `Event`, `Event(value)` or `sensor=value`",
        ),
    ] {
        assert_eq!(run(script).unwrap_err().to_string(), message, "{script}");
    }
}

#[test]
fn broken_requirements_follow_the_state() {
    let ir = ir();
    let mut sim = Simulator::new(&ir, None).unwrap();
    assert_eq!(sim.broken_requirements(), ["ready is false, needs true"]);
    for c in Command::parse_script("Go(600) speed=25").unwrap() {
        sim.run(&c).unwrap();
    }
    assert_eq!(sim.broken_requirements(), ["speed is 25, needs 10..20"]);
}

#[test]
fn machines_are_chosen_by_name() {
    let ir = ir();
    assert_eq!(
        Simulator::new(&ir, Some("Broken")).unwrap_err(),
        SimError::NoInitialState("Broken".to_string())
    );
    assert!(matches!(
        Simulator::new(&ir, Some("Nope")),
        Err(SimError::UnknownMachine(_))
    ));
}
