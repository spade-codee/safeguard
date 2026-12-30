//! Runs the simulator and the generated C side by side on the same random
//! event sequences, and requires identical behaviour: every actuator call
//! with its arguments, every trip to the fault hook, every resulting state.
//!
//! Skips when no C compiler is installed.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::process::Command as Process;

use common::ir_of;
use safeguard_codegen_c::{render, CFiles};
use safeguard_ir::Ir;
use safeguard_sim::{event_params, Command, Simulator, Value};
use safeguard_types::{has_errors, verify};

/// Exercises what the bundled examples do not: several guarded handlers for
/// one event, parameters in guards and arguments, `unhandled`, self
/// transitions with entry and exit actions, and nested operators.
const TRICKY: &str = r#"
sensor hot: bool
sensor level: percent
actuator report(value: percent, urgent: bool)
actuator beep()

state_machine Tricky {
  initial state Idle {
    requires { hot: true  level: 0..100 percent }
    entry { do beep() }
    exit  { do report(level, hot) }
    on Fill(amount: percent where amount > 10, fast: bool) where !hot && (level < 50 || fast) -> Busy {
      do report(amount, fast)
    }
    on Fill(amount: percent, fast: bool) where level >= 50 -> Idle
    on Stop -> unhandled
  }
  state Busy {
    requires { level: 0..100 percent }
    on Fill -> Busy { do beep() }
    on Stop where level != 20 -> Idle
    entry { do report(1.5, true) }
    exit  { do beep() }
  }
  global { on Reset -> Idle }
}
"#;

/// Small deterministic generator, so a failure is reproducible.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }

    fn value(&mut self, ty: &str) -> String {
        if ty == "bool" {
            ["true", "false"][self.below(2)].to_string()
        } else {
            [0, 5, 10, 11, 20, 49, 50, 80, 499, 500, 600][self.below(11)].to_string()
        }
    }
}

fn c_value(v: &Value) -> String {
    match v {
        Value::Bool(b) => u8::from(*b).to_string(),
        Value::Number(n) => format!("{n}"),
        Value::Text(t) => t.clone(),
    }
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Build a random scenario as simulator commands and the same thing in C,
/// returning the simulator's trace and the C `main` body.
fn scenario(ir: &Ir, seed: u64) -> (String, String) {
    let machine = &ir.machines[0];
    let lower = snake(&machine.name.value);
    let upper = lower.to_uppercase();
    let events: Vec<&String> = machine.events.iter().collect();
    let mut random = Random(seed);
    let mut sim = Simulator::new(ir, None).expect("starts");
    let mut trace = String::new();
    let mut body = String::new();
    for call in sim.initial_calls() {
        write_call(&mut trace, call);
    }
    for _ in 0..400 {
        if !ir.sensors.is_empty() && random.below(3) == 0 {
            let sensor = &ir.sensors[random.below(ir.sensors.len())];
            let (name, value) = (&sensor.name.value, random.value(&sensor.ty.value));
            writeln!(body, "    s_{name} = {value};").unwrap();
            sim.run(&Command::Set {
                sensor: name.clone(),
                value,
            })
            .expect("sets");
            continue;
        }
        let event = events[random.below(events.len())];
        let params = event_params(machine, event);
        let mut args = Vec::new();
        for p in params {
            let value = random.value(&p.ty.value);
            writeln!(
                body,
                "    data.{}.{} = {value};",
                snake(event),
                p.name.value
            )
            .unwrap();
            args.push((None, value));
        }
        let step = sim
            .run(&Command::Send {
                event: event.clone(),
                args,
            })
            .expect("runs")
            .expect("is an event");
        if step.outcome.is_fault() {
            writeln!(trace, "fault {} {}", step.from, step.event).unwrap();
        }
        for call in &step.calls {
            write_call(&mut trace, call);
        }
        let position = machine.state_by_name(&step.to).unwrap().index();
        writeln!(trace, "state {position}").unwrap();
        let has_data = machine
            .events
            .iter()
            .any(|e| !event_params(machine, e).is_empty());
        writeln!(
            body,
            "    sg_{lower}_dispatch(&ctx, SG_{upper}_EVENT_{}{}); printf(\"state %d\\n\", (int)ctx.state);",
            snake(event).to_uppercase(),
            if has_data { ", &data" } else { "" },
        )
        .unwrap();
        if has_data && random.below(20) == 0 && !params.is_empty() {
            // An event delivered without its data must reach the fault hook.
            // The simulator refuses to build such an event, so only C runs it.
            writeln!(
                body,
                "    {{ int before = (int)ctx.state; quiet = 1; faults = 0; sg_{lower}_dispatch(&ctx, SG_{upper}_EVENT_{}, NULL); quiet = 0; if ({} && ((int)ctx.state != before || faults != 1)) return 2; ctx.state = (sg_{lower}_state_t)before; }}",
                snake(event).to_uppercase(),
                i32::from(machine.state(machine.state_by_name(&step.to).unwrap())
                    .transitions.iter().filter(|t| t.event.value == *event)
                    .all(|t| !t.event_params.is_empty())),
            )
            .unwrap();
        }
    }
    (trace, body)
}

fn write_call(trace: &mut String, call: &safeguard_sim::Call) {
    let args: Vec<String> = call.args.iter().map(c_value).collect();
    writeln!(trace, "call {} {}", call.actuator, args.join(" ")).unwrap();
}

fn firmware(ir: &Ir, body: &str) -> (String, String) {
    let mut types = BTreeSet::new();
    types.extend(ir.sensors.iter().map(|s| s.ty.value.as_str()));
    types.extend(
        ir.actuators
            .iter()
            .flat_map(|a| a.params.iter().map(|p| p.ty.value.as_str())),
    );
    for m in &ir.machines {
        for e in &m.events {
            types.extend(event_params(m, e).iter().map(|p| p.ty.value.as_str()));
        }
    }
    let typedefs = types
        .iter()
        .filter(|t| !["bool", "string"].contains(t))
        .fold(String::new(), |s, t| s + &format!("typedef double {t};\n"));

    let mut c = String::from(
        "#include <stdio.h>\n#include \"safeguard_fsm.h\"\nstatic int quiet, faults;\n\
         void safeguard_unhandled_event(const char *m, const char *s, const char *e) {\n\
         (void)m; faults++; if (!quiet) printf(\"fault %s %s\\n\", s, e); }\n",
    );
    for s in &ir.sensors {
        let (name, ty) = (&s.name.value, &s.ty.value);
        writeln!(
            c,
            "static {ty} s_{name}; {ty} sg_sensor_{name}(void) {{ return s_{name}; }}"
        )
        .unwrap();
    }
    for a in &ir.actuators {
        let params: Vec<String> = a
            .params
            .iter()
            .map(|p| {
                let ty = if p.ty.value == "string" {
                    "const char *"
                } else {
                    &p.ty.value
                };
                format!("{ty} {}", p.name.value)
            })
            .collect();
        let formats: Vec<&str> = a
            .params
            .iter()
            .map(|p| match p.ty.value.as_str() {
                "bool" => "%d",
                "string" => "%s",
                _ => "%g",
            })
            .collect();
        let values = a
            .params
            .iter()
            .fold(String::new(), |s, p| s + ", " + &p.name.value);
        writeln!(
            c,
            "void {}({}) {{ if (!quiet) printf(\"call {} {}\\n\"{values}); }}",
            a.name.value,
            if params.is_empty() {
                "void".to_string()
            } else {
                params.join(", ")
            },
            a.name.value,
            formats.join(" "),
        )
        .unwrap();
    }
    let machine = &ir.machines[0];
    let lower = snake(&machine.name.value);
    writeln!(c, "int main(void) {{\n    sg_{lower}_context_t ctx;").unwrap();
    if machine
        .events
        .iter()
        .any(|e| !event_params(machine, e).is_empty())
    {
        writeln!(c, "    sg_{lower}_event_data_t data;").unwrap();
    }
    writeln!(c, "    sg_{lower}_init(&ctx);\n{body}    return 0;\n}}").unwrap();
    (typedefs, c)
}

#[test]
fn simulator_and_generated_c_behave_identically() {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    if Process::new(&cc).arg("--version").output().is_err() {
        eprintln!("`{cc}` not available, skipping");
        return;
    }
    let programs = [
        (
            "traffic",
            include_str!("../../../examples/traffic_light.sg"),
        ),
        (
            "autopilot",
            include_str!("../../../examples/autopilot_lane_change.sg"),
        ),
        ("tricky", TRICKY),
    ];
    for (name, source) in programs {
        let ir = ir_of(source);
        assert!(!has_errors(&verify(&ir)), "{name}: {:#?}", verify(&ir));
        for seed in 1..=3 {
            let (expected, body) = scenario(&ir, seed);
            let (types, driver) = firmware(&ir, &body);
            let CFiles { header, source } = render(&ir);
            let dir = std::env::temp_dir().join(format!(
                "safeguard-sim-{}-{name}-{seed}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            for (file, text) in [
                ("safeguard_user_types.h", &types),
                ("safeguard_fsm.h", &header),
                ("safeguard_fsm.c", &source),
                ("main.c", &driver),
            ] {
                fs::write(dir.join(file), text).unwrap();
            }
            let built = Process::new(&cc)
                .args(["-std=c99", "-Wall", "-Wextra", "-Werror", "-o"])
                .args([
                    dir.join("fsm"),
                    dir.join("main.c"),
                    dir.join("safeguard_fsm.c"),
                ])
                .output()
                .unwrap();
            assert!(
                built.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&built.stderr)
            );
            let ran = Process::new(dir.join("fsm")).output().unwrap();
            assert!(
                ran.status.success(),
                "{name} seed {seed}: missing event data was not a fault"
            );
            let actual = String::from_utf8(ran.stdout).unwrap();
            for (n, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
                assert_eq!(
                    want.trim_end(),
                    got.trim_end(),
                    "{name} seed {seed}, line {n}"
                );
            }
            assert_eq!(
                expected.lines().count(),
                actual.lines().count(),
                "{name} seed {seed}"
            );
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
