//! Checks the TLA+ output with TLC, the real model checker: the spec must
//! load, and must allow every move the simulator makes.
//!
//! If the spec forbade a move the machine can make, TLC could call an
//! unsafe design correct. The simulator is itself tested against the
//! generated C, so this ties the spec to the code that gets flashed.
//!
//! Needs Java, and the path of `tla2tools.jar` in `SAFEGUARD_TLC_JAR`.
//! Skips when that is not set. CI sets it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::process::Command as Process;

use common::{ir_of, Random, ALL_EXAMPLES};
use safeguard_codegen_tlaplus::render;
use safeguard_ir::Ir;
use safeguard_sim::{event_params, Command, Outcome, Simulator, Value};

/// Every move a random run of each machine makes, as a TLA+ condition:
/// "in this state, with these sensors, the machine can step to that state".
fn observed_moves(ir: &Ir, seed: u64) -> BTreeSet<String> {
    let mut random = Random(seed);
    let mut moves = BTreeSet::new();
    for machine in &ir.machines {
        let name = &machine.name.value;
        let events: Vec<&String> = machine.events.iter().collect();
        let mut sim = Simulator::new(ir, Some(name)).expect("starts");
        for _ in 0..4000 {
            if !ir.sensors.is_empty() && random.below(3) == 0 {
                let sensor = &ir.sensors[random.below(ir.sensors.len())];
                sim.run(&Command::Set {
                    sensor: sensor.name.value.clone(),
                    value: random.value(&sensor.ty.value),
                })
                .expect("sets");
                continue;
            }
            let event = events[random.below(events.len())].clone();
            let args = event_params(machine, &event)
                .iter()
                .map(|p| (None, random.value(&p.ty.value)))
                .collect();
            let step = sim
                .run(&Command::Send { event, args })
                .expect("runs")
                .expect("is an event");
            if step.outcome != Outcome::Moved {
                continue;
            }
            let mut before = format!("{name}_state = \"{}\"", step.from);
            for (sensor, value) in sim.sensors() {
                if let Value::Bool(on) = value {
                    let on = if *on { "TRUE" } else { "FALSE" };
                    write!(before, " /\\ sensor_{sensor} = {on}").unwrap();
                }
            }
            moves.insert(format!(
                "({before}) => ENABLED ({name}_Next /\\ {name}_state' = \"{}\")",
                step.to
            ));
        }
    }
    moves
}

/// Run TLC on the program's spec. Returns its output if it found a problem.
fn tlc(jar: &str, name: &str, ir: &Ir, moves: &BTreeSet<String>) -> Result<(), String> {
    let mut extra = String::from("ObservedMovesAllowed ==\n");
    for m in moves {
        writeln!(extra, "    /\\ ({m})").unwrap();
    }
    let spec = render(ir);
    let body = spec.trim_end().strip_suffix("====").expect("module ends");
    let dir = std::env::temp_dir().join(format!("safeguard-tlc-{}-{name}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Safeguard.tla"), format!("{body}{extra}====\n")).unwrap();
    fs::write(
        dir.join("Safeguard.cfg"),
        "SPECIFICATION Spec\nINVARIANTS TypeOK ObservedMovesAllowed\nCHECK_DEADLOCK FALSE\n",
    )
    .unwrap();
    let ran = Process::new("java")
        .args(["-XX:+UseParallelGC", "-cp", jar, "tlc2.TLC"])
        .args(["-config", "Safeguard.cfg", "Safeguard.tla"])
        .current_dir(&dir)
        .output()
        .expect("java must be installed when SAFEGUARD_TLC_JAR is set");
    fs::remove_dir_all(&dir).unwrap();
    let output = String::from_utf8_lossy(&ran.stdout).into_owned();
    if ran.status.success() && output.contains("No error has been found") {
        Ok(())
    } else {
        Err(output + &String::from_utf8_lossy(&ran.stderr))
    }
}

/// The path of the TLC jar, or `None` when these tests should be skipped.
fn tlc_jar() -> Option<String> {
    let jar = std::env::var("SAFEGUARD_TLC_JAR").ok();
    if jar.is_none() {
        eprintln!("SAFEGUARD_TLC_JAR not set, skipping");
    }
    jar
}

/// A random guard over two bool sensors, a numeric sensor and a parameter.
fn random_guard(random: &mut Random, depth: usize) -> String {
    if depth == 0 || random.below(5) == 0 {
        return ["a", "b", "a", "b", "level > 50", "level <= 10", "p >= 20"][random.below(7)]
            .to_string();
    }
    let left = random_guard(random, depth - 1);
    match random.below(7) {
        0 | 1 => format!("!({left})"),
        n => {
            let op = ["&&", "&&", "||", "||", "=="][n - 2];
            format!("({left}) {op} ({})", random_guard(random, depth - 1))
        }
    }
}

#[test]
fn examples_allow_every_simulated_move() {
    let Some(jar) = tlc_jar() else { return };
    for (name, source) in ALL_EXAMPLES {
        let ir = ir_of(source);
        let moves = observed_moves(&ir, 1);
        assert!(!moves.is_empty(), "{name}: nothing was tested");
        if let Err(output) = tlc(&jar, name, &ir, &moves) {
            panic!("{name}:\n{output}");
        }
    }
}

#[test]
fn random_guards_allow_every_simulated_move() {
    let Some(jar) = tlc_jar() else { return };
    for seed in 1..=3 {
        let mut random = Random(seed);
        // One target state per guard, so no other handler can stand in for
        // a move that the spec wrongly forbids.
        let (mut handlers, mut targets) = (String::new(), String::new());
        for i in 0..40 {
            let guard = random_guard(&mut random, 3);
            writeln!(handlers, "    on E{i}(p: count) where {guard} -> T{i}").unwrap();
            writeln!(targets, "  state T{i} {{ on Back -> Start }}").unwrap();
        }
        let source = format!(
            "sensor a: bool\nsensor b: bool\nsensor level: percent\n\
             state_machine M {{\n  initial state Start {{\n{handlers}  }}\n{targets}}}\n"
        );
        let ir = ir_of(&source);
        let moves = observed_moves(&ir, seed);
        assert!(moves.len() > 60, "only {} moves were tested", moves.len());
        if let Err(output) = tlc(&jar, &format!("random-{seed}"), &ir, &moves) {
            panic!("seed {seed}:\n{source}\n{output}");
        }
    }
}
