//! TLA+ code generator for Safeguard.
//!
//! [`render`] takes an [`Ir`] and returns a self-contained TLA+ module
//! (`---- MODULE Safeguard ----`) that the TLC model checker can load
//! directly. The output is designed to be read by an engineer, not just
//! a tool — the section banners, identifier shape, and disjunction
//! layout follow the conventions in Lamport's *Specifying Systems*.
//!
//! ## What the generated module contains
//!
//! - One `VARIABLE <Machine>_state` per state machine.
//! - One `VARIABLE sensor_<name>` per `bool` sensor, and per number
//!   sensor that a guard compares with a constant.
//! - For each machine, a set constant `<Machine>_States`, an initial
//!   predicate `<Machine>_Init`, a type invariant `<Machine>_TypeOK`,
//!   and a transition disjunction `<Machine>_Next`.
//! - One sub-action per resolved transition, named
//!   `<Machine>_<State>_<Event>_<Index>`. The action asserts the current
//!   state, asserts the (translatable subset of the) guard, primes the
//!   state variable, and leaves every other variable `UNCHANGED`.
//! - An `EnvironmentStep` action — present iff there is at least one
//!   sensor variable — that lets the world flip any sensor between machine
//!   steps. Without it, TLC would only explore the sensor values the
//!   `Init` happened to commit to.
//! - The composite `Init`, `TypeOK`, `Next`, and
//!   `Spec == Init /\ [][Next]_Vars`.
//!
//! ## Deliberate scope (v1)
//!
//! 1. **Number sensors become regions.** A guard only asks which side of
//!    a constant a sensor is on, so `speed > 5` needs three values, not
//!    every speed: below 5, exactly 5, above 5. This is exact. Comparing
//!    two sensors with each other is not supported, and text sensors
//!    are dropped.
//! 2. **Actions and event parameters drop.** TLA+ is a pure state
//!    model; `do alert_driver("...")` has no representation here, and
//!    event parameters carry no machine state. A guard that references
//!    an event parameter is weakened, never
//!    strengthened, so the spec allows every behaviour the machine has
//!    and possibly some extra ones.
//! 3. **Unhandled and undefined targets emit no sub-action.** A state
//!    whose effective transition list resolves to nothing becomes a TLC
//!    deadlock — which is exactly the situation Safeguard's SG009
//!    catches statically.
//! 4. **No fairness assumptions.** Safety only; liveness is out of
//!    scope for v1.
//!
//! ## Why no errors
//!
//! Rendering is total. Any [`Ir`] produces valid TLA+ — there is no
//! error path, so [`render`] returns `String`, not `Result<String, _>`.
//! Defects that the verifier catches (missing handlers, undefined
//! targets, deadlock SCCs) leave their imprint on the *behaviour* of
//! the spec, not on whether the spec exists.

use std::fmt::Write;

use safeguard_ir::{Ir, Machine, StateNode, Transition, TransitionTargetRef};
use safeguard_parser::ast::{BinaryOp, Expr, Lit, UnaryOp};

/// Render an entire [`Ir`] as one TLA+ module.
///
/// The result is deterministic: states iterate in graph `NodeIndex`
/// order (which mirrors source order), transitions iterate in source
/// order, and sensor variables follow declaration order. The same IR
/// always renders to a byte-identical module.
///
/// The TLC convention is that the module name in the `---- MODULE name
/// ----` header must match the file name on disk. The CLI writes this
/// output to `Safeguard.tla`.
pub fn render(ir: &Ir) -> String {
    let mut out = String::new();

    let sensors = modelled_sensors(ir);

    let machines: Vec<&Machine> = ir.machines.iter().filter(|m| m.initial.is_some()).collect();

    emit_header(&mut out);

    if !machines.is_empty() {
        emit_section_banner(&mut out, "State enumerations");
        for m in &machines {
            emit_state_set(&mut out, m);
        }
        let _ = writeln!(out);
    }

    let vars = collect_vars(&machines, &sensors);

    if !vars.is_empty() {
        emit_section_banner(&mut out, "Variables");
        for v in &vars {
            let _ = writeln!(out, "VARIABLE {v}");
        }
        for sensor in &sensors {
            emit_region_key(&mut out, sensor);
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "Vars == << {} >>", vars.join(", "));
        let _ = writeln!(out);
    }

    if !machines.is_empty() {
        emit_section_banner(&mut out, "Per-machine actions");
        for m in &machines {
            emit_machine(&mut out, m, &sensors, &vars);
        }
    }

    if !sensors.is_empty() {
        emit_section_banner(
            &mut out,
            "Environment step (non-deterministic sensor flips)",
        );
        emit_environment_step(&mut out, &sensors, &vars);
    }

    emit_section_banner(&mut out, "Composite spec");
    emit_composite(&mut out, &machines, &sensors, !vars.is_empty());

    let _ = writeln!(out, "====");
    out
}

// ─── Sensors ─────────────────────────────────────────────────────────

/// A sensor that the spec has a variable for.
#[derive(Clone)]
struct Sensor<'a> {
    name: &'a str,
    /// For a number sensor, the constants that guards compare it with, in
    /// increasing order. `None` for a bool sensor.
    constants: Option<Vec<f64>>,
}

impl Sensor<'_> {
    /// The set of values the variable takes.
    fn values(&self) -> String {
        match &self.constants {
            None => "BOOLEAN".to_string(),
            Some(constants) => format!("0..{}", constants.len() * 2),
        }
    }

    /// Which region a reading falls in. Constant number `i` is region
    /// `2i + 1`, and the gaps around the constants are the even regions, so
    /// regions are ordered the same way as the readings in them.
    fn region(&self, reading: f64) -> Option<usize> {
        let constants = self.constants.as_ref()?;
        let below = constants.iter().filter(|c| **c < reading).count();
        Some(below * 2 + usize::from(constants.contains(&reading)))
    }
}

/// The value of `sensor_<name>` in the spec when the number sensor `name`
/// reads `reading`, or `None` if the spec has no such number sensor.
///
/// Use it to relate a real reading to a state in a TLC trace.
pub fn sensor_region(ir: &Ir, name: &str, reading: f64) -> Option<usize> {
    modelled_sensors(ir)
        .iter()
        .find(|s| s.name == name)?
        .region(reading)
}

/// Every bool sensor, and every number sensor that some guard compares with
/// a constant, in declaration order.
fn modelled_sensors(ir: &Ir) -> Vec<Sensor<'_>> {
    ir.sensors
        .iter()
        .filter_map(|s| {
            let name = s.name.value.as_str();
            let constants = match s.ty.value.as_str() {
                "bool" => None,
                "string" => return None,
                _ => {
                    let mut found = Vec::new();
                    for m in &ir.machines {
                        for t in m.graph.node_indices().flat_map(|n| &m.state(n).transitions) {
                            if let (Some(guard), false) = (&t.guard, hidden_by_parameter(t, name)) {
                                collect_constants(guard, name, &mut found);
                            }
                        }
                    }
                    found.sort_by(f64::total_cmp);
                    found.dedup();
                    if found.is_empty() {
                        return None;
                    }
                    Some(found)
                }
            };
            Some(Sensor { name, constants })
        })
        .collect()
}

/// An event parameter takes the place of a sensor of the same name.
fn hidden_by_parameter(t: &Transition, sensor: &str) -> bool {
    t.event_params.iter().any(|p| p.name.value == sensor)
}

fn collect_constants(e: &Expr, sensor: &str, found: &mut Vec<f64>) {
    match e {
        Expr::Lit(_) | Expr::Ident(_) => {}
        Expr::Unary { expr, .. } => collect_constants(expr, sensor, found),
        Expr::Binary { op, lhs, rhs, .. } => match sensor_and_constant(op, lhs, rhs) {
            Some((name, constant, _)) if name == sensor => found.push(constant),
            _ => {
                collect_constants(lhs, sensor, found);
                collect_constants(rhs, sensor, found);
            }
        },
    }
}

/// The name and number in `name <op> number` or `number <op> name`, and
/// whether the name comes first.
fn sensor_and_constant<'e>(
    op: &BinaryOp,
    lhs: &'e Expr,
    rhs: &'e Expr,
) -> Option<(&'e str, f64, bool)> {
    if matches!(op, BinaryOp::And | BinaryOp::Or) {
        return None;
    }
    let number = |e: &Expr| match e {
        Expr::Lit(l) => match &l.value {
            Lit::Int(n) => Some(*n as f64),
            Lit::Float(x) => Some(*x),
            Lit::Bool(_) | Lit::Str(_) => None,
        },
        _ => None,
    };
    match (lhs, rhs) {
        (Expr::Ident(name), other) => Some((name.value.as_str(), number(other)?, true)),
        (other, Expr::Ident(name)) => Some((name.value.as_str(), number(other)?, false)),
        _ => None,
    }
}

/// Explain a number sensor's regions to whoever reads a TLC trace.
fn emit_region_key(out: &mut String, sensor: &Sensor<'_>) {
    let Some(constants) = &sensor.constants else {
        return;
    };
    let _ = writeln!(
        out,
        "\\* sensor_{} holds a region, not a reading:",
        sensor.name
    );
    for (i, c) in constants.iter().enumerate() {
        let gap = match i.checked_sub(1).and_then(|before| constants.get(before)) {
            Some(before) => format!("between {before} and {c}"),
            None => format!("below {c}"),
        };
        let _ = writeln!(out, "\\*   {} = {gap}", i * 2);
        let _ = writeln!(out, "\\*   {} = exactly {c}", i * 2 + 1);
    }
    if let Some(last) = constants.last() {
        let _ = writeln!(out, "\\*   {} = above {last}", constants.len() * 2);
    }
}

// ─── Section helpers ─────────────────────────────────────────────────

fn emit_header(out: &mut String) {
    let _ = writeln!(out, "---- MODULE Safeguard ----");
    let _ = writeln!(out, "EXTENDS Naturals, FiniteSets");
    let _ = writeln!(out);
    let _ = writeln!(out, "\\* Auto-generated by safeguard-codegen-tlaplus.");
    let _ = writeln!(
        out,
        "\\* Do not edit by hand — regenerate with `safeguard tla`."
    );
    let _ = writeln!(out);
}

fn emit_section_banner(out: &mut String, title: &str) {
    let _ = writeln!(
        out,
        "\\* ─── {title} ───────────────────────────────────────"
    );
}

/// Collect the variable list in the order it should appear in `Vars`
/// and in every `UNCHANGED` clause: machine state variables first
/// (source order), then sensors (declaration order). Stable order
/// is what makes the snapshot tests stable.
fn collect_vars(machines: &[&Machine], sensors: &[Sensor<'_>]) -> Vec<String> {
    let mut vars: Vec<String> = Vec::new();
    for m in machines {
        vars.push(format!("{}_state", m.name.value));
    }
    for s in sensors {
        vars.push(format!("sensor_{}", s.name));
    }
    vars
}

// ─── Per-machine emission ────────────────────────────────────────────

fn emit_state_set(out: &mut String, m: &Machine) {
    let states: Vec<String> = m
        .graph
        .node_indices()
        .map(|nx| format!("\"{}\"", m.state(nx).name.value))
        .collect();
    let _ = writeln!(
        out,
        "{}_States == {{ {} }}",
        m.name.value,
        states.join(", "),
    );
}

fn emit_machine(out: &mut String, m: &Machine, sensors: &[Sensor<'_>], vars: &[String]) {
    let mname = &m.name.value;
    let state_var = format!("{mname}_state");

    // Init: pin the state variable to the initial state's name.
    // `machines` is pre-filtered to only those with an initial state,
    // so the unwrap-or-else default branch is unreachable in practice;
    // we still emit a safe fallback rather than panic.
    let init_state = m
        .initial
        .map(|ix| m.state(ix).name.value.clone())
        .unwrap_or_else(|| "Undefined".to_string());
    let _ = writeln!(out, "{mname}_Init == {state_var} = \"{init_state}\"");
    let _ = writeln!(out, "{mname}_TypeOK == {state_var} \\in {mname}_States");
    let _ = writeln!(out);

    // Per-transition sub-actions.
    let mut action_names: Vec<String> = Vec::new();
    for nx in m.graph.node_indices() {
        let s = m.state(nx);
        for (idx, t) in s.transitions.iter().enumerate() {
            if let Some(name) = emit_transition_action(out, m, s, t, idx, sensors, vars) {
                action_names.push(name);
            }
        }
    }

    // Machine-level Next: disjunction over every sub-action. Empty
    // disjunction reduces to FALSE — the spec is then deadlocked from
    // the start, which is the right behaviour for a degenerate machine.
    if action_names.is_empty() {
        let _ = writeln!(out, "{mname}_Next == FALSE");
    } else {
        let _ = writeln!(out, "{mname}_Next ==");
        for name in &action_names {
            let _ = writeln!(out, "    \\/ {name}");
        }
    }
    let _ = writeln!(out);
}

/// Emit one transition sub-action. Returns the action name if a
/// resolved-target transition produced an action, or `None` if the
/// transition was `unhandled` / undefined (no action emitted).
fn emit_transition_action(
    out: &mut String,
    m: &Machine,
    s: &StateNode,
    t: &Transition,
    idx: usize,
    sensors: &[Sensor<'_>],
    vars: &[String],
) -> Option<String> {
    let target_state = match &t.target {
        TransitionTargetRef::State(ix) => m.state(*ix).name.value.clone(),
        TransitionTargetRef::Unhandled(_) | TransitionTargetRef::Undefined(_) => return None,
    };

    let mname = &m.name.value;
    let state_var = format!("{mname}_state");
    let action = format!("{mname}_{}_{}_{idx}", s.name.value, t.event.value);

    let _ = writeln!(out, "{action} ==");
    let _ = writeln!(out, "    /\\ {state_var} = \"{}\"", s.name.value);
    if let Some(guard) = &t.guard {
        // An event parameter hides a sensor of the same name.
        let visible: Vec<Sensor<'_>> = sensors
            .iter()
            .filter(|s| !hidden_by_parameter(t, s.name))
            .cloned()
            .collect();
        if let Some(translated) = tla_guard(guard, &visible) {
            let _ = writeln!(out, "    /\\ {translated}");
        }
    }
    let _ = writeln!(out, "    /\\ {state_var}' = \"{target_state}\"");

    // Everything except this machine's state variable is UNCHANGED.
    // Other machines' state variables stay put — machines step one at a
    // time, which keeps the state space tractable.
    let unchanged: Vec<&str> = vars
        .iter()
        .filter(|v| v.as_str() != state_var.as_str())
        .map(String::as_str)
        .collect();
    if !unchanged.is_empty() {
        let _ = writeln!(out, "    /\\ UNCHANGED << {} >>", unchanged.join(", "));
    }
    let _ = writeln!(out);

    Some(action)
}

fn emit_environment_step(out: &mut String, sensors: &[Sensor<'_>], vars: &[String]) {
    let _ = writeln!(out, "EnvironmentStep ==");
    for s in sensors {
        let _ = writeln!(out, "    /\\ sensor_{}' \\in {}", s.name, s.values());
    }
    let machine_vars: Vec<&str> = vars
        .iter()
        .filter(|v| !v.starts_with("sensor_"))
        .map(String::as_str)
        .collect();
    if !machine_vars.is_empty() {
        let _ = writeln!(out, "    /\\ UNCHANGED << {} >>", machine_vars.join(", "));
    }
    let _ = writeln!(out);
}

// ─── Composite operators ─────────────────────────────────────────────

fn emit_composite(out: &mut String, machines: &[&Machine], sensors: &[Sensor<'_>], has_vars: bool) {
    if !sensors.is_empty() {
        let _ = writeln!(out, "SensorsInit ==");
        for s in sensors {
            let _ = writeln!(out, "    /\\ sensor_{} \\in {}", s.name, s.values());
        }
        let _ = writeln!(out);
    }

    // Init
    let mut init_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_Init", m.name.value))
        .collect();
    if !sensors.is_empty() {
        init_parts.push("SensorsInit".to_string());
    }
    emit_conjunction(out, "Init", &init_parts, "TRUE");

    // TypeOK
    let mut typeok_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_TypeOK", m.name.value))
        .collect();
    for s in sensors {
        typeok_parts.push(format!("sensor_{} \\in {}", s.name, s.values()));
    }
    emit_conjunction(out, "TypeOK", &typeok_parts, "TRUE");

    // Next
    let mut next_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_Next", m.name.value))
        .collect();
    if !sensors.is_empty() {
        next_parts.push("EnvironmentStep".to_string());
    }
    emit_disjunction(out, "Next", &next_parts, "FALSE");

    // Spec
    if has_vars {
        let _ = writeln!(out, "Spec == Init /\\ [][Next]_Vars");
    } else {
        let _ = writeln!(out, "Spec == Init");
    }
    let _ = writeln!(out);
}

/// Emit `name == <parts joined by /\>`, falling back to `default` when
/// `parts` is empty. Single-element conjunctions render inline; multi-
/// element ones use the indented `/\ ...` block form.
fn emit_conjunction(out: &mut String, name: &str, parts: &[String], default: &str) {
    match parts.len() {
        0 => {
            let _ = writeln!(out, "{name} == {default}");
        }
        1 => {
            let _ = writeln!(out, "{name} == {}", parts[0]);
        }
        _ => {
            let _ = writeln!(out, "{name} ==");
            for p in parts {
                let _ = writeln!(out, "    /\\ {p}");
            }
        }
    }
    let _ = writeln!(out);
}

/// Disjunction sibling of [`emit_conjunction`]. Same layout rules with
/// `\/` instead of `/\`.
fn emit_disjunction(out: &mut String, name: &str, parts: &[String], default: &str) {
    match parts.len() {
        0 => {
            let _ = writeln!(out, "{name} == {default}");
        }
        1 => {
            let _ = writeln!(out, "{name} == {}", parts[0]);
        }
        _ => {
            let _ = writeln!(out, "{name} ==");
            for p in parts {
                let _ = writeln!(out, "    \\/ {p}");
            }
        }
    }
    let _ = writeln!(out);
}

// ─── Expression translation ─────────────────────────────────────────

/// Translate a guard into a TLA+ condition that holds whenever the guard
/// does.
///
/// Parts with no TLA+ form (event parameters, text, and comparisons between
/// two sensors) are dropped only where that makes the condition *weaker*.
/// `None` means nothing useful is left, and the caller omits the guard.
///
/// This way the spec allows every behaviour the machine has, so TLC cannot
/// miss a failure. It may allow extra ones, so a counterexample should be
/// replayed with `safeguard simulate` before it is trusted.
fn tla_guard(e: &Expr, sensors: &[Sensor<'_>]) -> Option<String> {
    match tla_exact(e, sensors) {
        Some((text, Kind::Bool)) => Some(text),
        Some((_, Kind::Int)) => None,
        None => tla_weaken(e, false, sensors),
    }
}

/// A condition implied by `e`, or by its negation when `negated` is set.
///
/// A conjunction may lose a side and stay implied. A disjunction may not:
/// `a || unknown` can hold while `a` is false. Negation swaps the two.
fn tla_weaken(e: &Expr, negated: bool, sensors: &[Sensor<'_>]) -> Option<String> {
    match e {
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
            ..
        } => tla_weaken(expr, !negated, sensors),
        Expr::Binary {
            op: op @ (BinaryOp::And | BinaryOp::Or),
            lhs,
            rhs,
            ..
        } => {
            let l = tla_weaken(lhs, negated, sensors);
            let r = tla_weaken(rhs, negated, sensors);
            if matches!(op, BinaryOp::And) != negated {
                match (l, r) {
                    (Some(l), Some(r)) => Some(format!("({l}) /\\ ({r})")),
                    (l, r) => l.or(r),
                }
            } else {
                Some(format!("({}) \\/ ({})", l?, r?))
            }
        }
        _ => match tla_exact(e, sensors)? {
            (text, Kind::Bool) if negated => Some(format!("~({text})")),
            (text, Kind::Bool) => Some(text),
            (_, Kind::Int) => None,
        },
    }
}

/// A comparison of a number sensor with a constant, as a test on its region.
fn tla_region_test(
    op: &BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    sensors: &[Sensor<'_>],
) -> Option<String> {
    let (name, constant, sensor_first) = sensor_and_constant(op, lhs, rhs)?;
    let region = sensors.iter().find(|s| s.name == name)?.region(constant)?;
    let symbol = match op {
        BinaryOp::Eq => "=",
        BinaryOp::Neq => "#",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And | BinaryOp::Or => return None,
    };
    Some(if sensor_first {
        format!("sensor_{name} {symbol} {region}")
    } else {
        format!("{region} {symbol} sensor_{name}")
    })
}

/// TLC rejects comparisons between different kinds of value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
}

/// Translate an expression exactly, or return `None` if any part of it has
/// no TLA+ form.
fn tla_exact(e: &Expr, sensors: &[Sensor<'_>]) -> Option<(String, Kind)> {
    match e {
        Expr::Lit(s) => match &s.value {
            Lit::Bool(true) => Some(("TRUE".to_string(), Kind::Bool)),
            Lit::Bool(false) => Some(("FALSE".to_string(), Kind::Bool)),
            Lit::Int(n) => Some((n.to_string(), Kind::Int)),
            Lit::Float(_) | Lit::Str(_) => None,
        },
        Expr::Ident(name) => sensors
            .iter()
            .any(|s| s.name == name.value && s.constants.is_none())
            .then(|| (format!("sensor_{}", name.value), Kind::Bool)),
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
            ..
        } => match tla_exact(expr, sensors)? {
            (inner, Kind::Bool) => Some((format!("~({inner})"), Kind::Bool)),
            (_, Kind::Int) => None,
        },
        Expr::Binary { op, lhs, rhs, .. } => {
            if let Some(text) = tla_region_test(op, lhs, rhs, sensors) {
                return Some((text, Kind::Bool));
            }
            let (l, left_kind) = tla_exact(lhs, sensors)?;
            let (r, right_kind) = tla_exact(rhs, sensors)?;
            let (symbol, allowed) = match op {
                BinaryOp::And => ("/\\", left_kind == Kind::Bool),
                BinaryOp::Or => ("\\/", left_kind == Kind::Bool),
                BinaryOp::Eq => ("=", true),
                BinaryOp::Neq => ("#", true),
                BinaryOp::Lt => ("<", left_kind == Kind::Int),
                BinaryOp::Le => ("<=", left_kind == Kind::Int),
                BinaryOp::Gt => (">", left_kind == Kind::Int),
                BinaryOp::Ge => (">=", left_kind == Kind::Int),
            };
            (allowed && left_kind == right_kind)
                .then(|| (format!("({l}) {symbol} ({r})"), Kind::Bool))
        }
    }
}

// ─── Unit tests ─────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use safeguard_ir::Ir;
    use safeguard_parser::parse;

    fn tla(src: &str) -> String {
        let program = parse(src).expect("test source must parse");
        let ir = Ir::from_program(&program);
        render(&ir)
    }

    #[test]
    fn empty_program_emits_valid_stub_module() {
        let out = tla("");
        assert!(out.starts_with("---- MODULE Safeguard ----"));
        assert!(out.contains("EXTENDS Naturals, FiniteSets"));
        assert!(out.trim_end().ends_with("===="));
        // No vars → Spec == Init, not [][Next]_Vars.
        assert!(out.contains("Spec == Init"));
    }

    #[test]
    fn single_machine_emits_state_set_and_init() {
        let out = tla(r#"
            state_machine Toggle {
                initial state Off { on Press -> On  }
                state         On  { on Press -> Off }
            }
        "#);
        assert!(out.contains("Toggle_States == { \"Off\", \"On\" }"));
        assert!(out.contains("VARIABLE Toggle_state"));
        assert!(out.contains("Toggle_Init == Toggle_state = \"Off\""));
        assert!(out.contains("Toggle_TypeOK == Toggle_state \\in Toggle_States"));
        assert!(out.contains("Toggle_Off_Press_0 =="));
        assert!(out.contains("Toggle_state = \"Off\""));
        assert!(out.contains("Toggle_state' = \"On\""));
    }

    #[test]
    fn bool_sensor_produces_environment_step() {
        let out = tla(r#"
            sensor armed: bool
            state_machine M {
                initial state A { on E -> A }
            }
        "#);
        assert!(out.contains("VARIABLE sensor_armed"));
        assert!(out.contains("EnvironmentStep =="));
        assert!(out.contains("sensor_armed' \\in BOOLEAN"));
        assert!(out.contains("SensorsInit"));
        // Bool sensors are unchanged by machine steps.
        assert!(out.contains("UNCHANGED << sensor_armed >>"));
    }

    #[test]
    fn number_sensor_no_guard_reads_is_left_out() {
        let out = tla(r#"
            sensor speed: speed_kph
            state_machine M {
                initial state A { on E -> A }
            }
        "#);
        assert!(!out.contains("sensor_speed"));
        assert!(!out.contains("EnvironmentStep"));
    }

    #[test]
    fn unhandled_target_emits_no_sub_action() {
        let out = tla(r#"
            state_machine M {
                initial state A { on E -> unhandled }
            }
        "#);
        assert!(!out.contains("M_A_E_0"));
        // No actions → machine-level Next collapses to FALSE.
        assert!(out.contains("M_Next == FALSE"));
    }

    #[test]
    fn undefined_target_emits_no_sub_action() {
        let out = tla(r#"
            state_machine M {
                initial state A { on E -> Nope }
            }
        "#);
        assert!(!out.contains("M_A_E_0"));
        assert!(out.contains("M_Next == FALSE"));
    }

    #[test]
    fn bool_sensor_guard_translates_inline() {
        let out = tla(r#"
            sensor clear: bool
            state_machine M {
                initial state A {
                    on Go where clear -> A
                }
            }
        "#);
        assert!(out.contains("sensor_clear"));
        // The guard should appear inside the action body.
        assert!(out.contains("/\\ sensor_clear"));
    }

    #[test]
    fn guard_with_only_event_param_degrades_to_no_guard() {
        // `duration` is an event parameter, not a sensor — it has no
        // TLA+ representation, so the conjunct must be dropped, not
        // emitted as FALSE.
        let out = tla(r#"
            state_machine M {
                initial state A {
                    on Timeout(duration: duration_ms where duration >= 500) -> A
                }
            }
        "#);
        // Action exists, but no guard line should reference `duration`.
        assert!(out.contains("M_A_Timeout_0 =="));
        assert!(!out.contains("duration"));
    }

    #[test]
    fn global_handler_folded_into_every_state() {
        let out = tla(r#"
            state_machine M {
                initial state A { on E -> A }
                state         B { on E -> A }
                global { on Reset -> A }
            }
        "#);
        // Reset action emitted for both states.
        assert!(out.contains("M_A_Reset_"));
        assert!(out.contains("M_B_Reset_"));
    }

    #[test]
    fn multiple_machines_share_one_module() {
        let out = tla(r#"
            state_machine One { initial state X { on E -> X } }
            state_machine Two { initial state Y { on E -> Y } }
        "#);
        assert!(out.contains("One_States"));
        assert!(out.contains("Two_States"));
        assert!(out.contains("VARIABLE One_state"));
        assert!(out.contains("VARIABLE Two_state"));
        // A One-step must leave Two_state unchanged.
        assert!(out.contains("UNCHANGED << Two_state >>"));
    }

    #[test]
    fn spec_terminator_is_present() {
        let out = tla(r#"
            state_machine M { initial state A { on E -> A } }
        "#);
        assert!(out.contains("Spec == Init /\\ [][Next]_Vars"));
        assert!(out.trim_end().ends_with("===="));
    }

    #[test]
    fn negation_translates_to_tilde() {
        let out = tla(r#"
            sensor armed: bool
            state_machine M {
                initial state A {
                    on E where !armed -> A
                }
            }
        "#);
        assert!(out.contains("~(sensor_armed)"));
    }

    /// The guard line emitted for `on E(p) where <guard>`, if there is one.
    fn guard_line(guard: &str) -> Option<String> {
        let out = tla(&format!(
            "sensor a: bool sensor b: bool
             state_machine M {{ initial state S {{ on E(p: count) where {guard} -> S }} }}"
        ));
        let action = out.split("M_S_E_0 ==\n").nth(1).unwrap();
        let line = action.lines().nth(1).unwrap().trim();
        (!line.contains("M_state'")).then(|| line.trim_start_matches("/\\ ").to_string())
    }

    #[test]
    fn untranslatable_parts_never_strengthen_a_guard() {
        for (guard, expected) in [
            // Dropping a side of a conjunction is safe.
            ("a && p > 5", Some("sensor_a")),
            ("!(a || p > 5)", Some("~(sensor_a)")),
            // Dropping a side of a disjunction would hide behaviour.
            ("a || p > 5", None),
            ("!(a && p > 5)", None),
            ("!(!(a || p > 5))", None),
            ("(a || p > 5) && b", Some("sensor_b")),
            ("(a && p > 5) || b", Some("(sensor_a) \\/ (sensor_b)")),
            // A partly translated operand cannot be compared.
            ("b == (a && p > 5)", None),
            // TLC rejects comparisons of a boolean with a number.
            ("a == 1", None),
            // Fully translatable guards stay exact.
            ("!(a && b)", Some("~((sensor_a) /\\ (sensor_b))")),
        ] {
            assert_eq!(guard_line(guard).as_deref(), expected, "guard `{guard}`");
        }
    }

    #[test]
    fn number_sensor_becomes_regions() {
        let out = tla("sensor speed: speed_kph
             state_machine M { initial state S {
                 on A where speed > 30 -> S
                 on B where 5.5 <= speed && speed != 30.0 -> S
             } }");
        assert!(out.contains("VARIABLE sensor_speed\n"), "{out}");
        assert!(out.contains("sensor_speed' \\in 0..4\n"), "{out}");
        assert!(out.contains("    /\\ sensor_speed > 3\n"), "{out}");
        assert!(
            out.contains("    /\\ (1 <= sensor_speed) /\\ (sensor_speed # 3)\n"),
            "{out}"
        );
        assert!(out.contains("\\*   2 = between 5.5 and 30\n"), "{out}");
    }

    #[test]
    fn readings_map_to_regions_in_order() {
        let program = parse(
            "sensor speed: speed_kph sensor idle: count
             state_machine M { initial state S { on A where speed > 30 || speed < 5 -> S } }",
        )
        .unwrap();
        let ir = Ir::from_program(&program);
        let regions: Vec<_> = [-1.0, 5.0, 5.1, 30.0, 99.0]
            .iter()
            .map(|v| sensor_region(&ir, "speed", *v).unwrap())
            .collect();
        assert_eq!(regions, [0, 1, 2, 3, 4]);
        assert_eq!(sensor_region(&ir, "idle", 1.0), None);
    }

    #[test]
    fn event_parameter_hides_a_sensor_of_the_same_name() {
        let out = tla("sensor a: bool
             state_machine M { initial state S { on E(a: bool) where a -> S } }");
        assert!(!out.contains("/\\ sensor_a\n"), "{out}");
    }

    #[test]
    fn machine_without_initial_is_skipped_from_module() {
        // No state marked `initial`. Such a machine produces no
        // variable, no Init, no Next — it would otherwise be unsound
        // (no starting state pin).
        let out = tla(r#"
            state_machine M {
                state A { on E -> A }
            }
        "#);
        assert!(!out.contains("VARIABLE M_state"));
        assert!(!out.contains("M_Init"));
        assert!(!out.contains("M_Next"));
    }
}
