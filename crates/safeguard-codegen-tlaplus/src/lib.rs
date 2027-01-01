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
//! - One `VARIABLE sensor_<name>` per declared `bool` sensor.
//! - For each machine, a set constant `<Machine>_States`, an initial
//!   predicate `<Machine>_Init`, a type invariant `<Machine>_TypeOK`,
//!   and a transition disjunction `<Machine>_Next`.
//! - One sub-action per resolved transition, named
//!   `<Machine>_<State>_<Event>_<Index>`. The action asserts the current
//!   state, asserts the (translatable subset of the) guard, primes the
//!   state variable, and leaves every other variable `UNCHANGED`.
//! - An `EnvironmentStep` action — present iff there is at least one
//!   bool sensor — that lets the world flip any sensor between machine
//!   steps. Without it, TLC would only explore the sensor values the
//!   `Init` happened to commit to.
//! - The composite `Init`, `TypeOK`, `Next`, and
//!   `Spec == Init /\ [][Next]_Vars`.
//!
//! ## Deliberate scope (v1)
//!
//! 1. **Bool sensors only.** Numeric and string sensors are dropped from
//!    the spec. TLC handles them poorly without bounded constants, and
//!    the static `requires`-clause checks Safeguard already runs cover
//!    the numeric envelope.
//! 2. **Actions and event parameters drop.** TLA+ is a pure state
//!    model; `do alert_driver("...")` has no representation here, and
//!    event parameters carry no machine state. A guard that references
//!    an event parameter or numeric sensor is weakened, never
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

    let bool_sensors: Vec<&str> = ir
        .sensors
        .iter()
        .filter(|s| s.ty.value == "bool")
        .map(|s| s.name.value.as_str())
        .collect();

    let machines: Vec<&Machine> = ir.machines.iter().filter(|m| m.initial.is_some()).collect();

    emit_header(&mut out);

    if !machines.is_empty() {
        emit_section_banner(&mut out, "State enumerations");
        for m in &machines {
            emit_state_set(&mut out, m);
        }
        let _ = writeln!(out);
    }

    let vars = collect_vars(&machines, &bool_sensors);

    if !vars.is_empty() {
        emit_section_banner(&mut out, "Variables");
        for v in &vars {
            let _ = writeln!(out, "VARIABLE {v}");
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "Vars == << {} >>", vars.join(", "));
        let _ = writeln!(out);
    }

    if !machines.is_empty() {
        emit_section_banner(&mut out, "Per-machine actions");
        for m in &machines {
            emit_machine(&mut out, m, &bool_sensors, &vars);
        }
    }

    if !bool_sensors.is_empty() {
        emit_section_banner(
            &mut out,
            "Environment step (non-deterministic sensor flips)",
        );
        emit_environment_step(&mut out, &bool_sensors, &vars);
    }

    emit_section_banner(&mut out, "Composite spec");
    emit_composite(&mut out, &machines, &bool_sensors, !vars.is_empty());

    let _ = writeln!(out, "====");
    out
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
/// (source order), then bool sensors (declaration order). Stable order
/// is what makes the snapshot tests stable.
fn collect_vars(machines: &[&Machine], bool_sensors: &[&str]) -> Vec<String> {
    let mut vars: Vec<String> = Vec::new();
    for m in machines {
        vars.push(format!("{}_state", m.name.value));
    }
    for s in bool_sensors {
        vars.push(format!("sensor_{s}"));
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

fn emit_machine(out: &mut String, m: &Machine, bool_sensors: &[&str], vars: &[String]) {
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
            if let Some(name) = emit_transition_action(out, m, s, t, idx, bool_sensors, vars) {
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
    bool_sensors: &[&str],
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
        let visible: Vec<&str> = bool_sensors
            .iter()
            .copied()
            .filter(|s| t.event_params.iter().all(|p| p.name.value != *s))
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

fn emit_environment_step(out: &mut String, bool_sensors: &[&str], vars: &[String]) {
    let _ = writeln!(out, "EnvironmentStep ==");
    for s in bool_sensors {
        let _ = writeln!(out, "    /\\ sensor_{s}' \\in BOOLEAN");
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

fn emit_composite(out: &mut String, machines: &[&Machine], bool_sensors: &[&str], has_vars: bool) {
    if !bool_sensors.is_empty() {
        let _ = writeln!(out, "SensorsInit ==");
        for s in bool_sensors {
            let _ = writeln!(out, "    /\\ sensor_{s} \\in BOOLEAN");
        }
        let _ = writeln!(out);
    }

    // Init
    let mut init_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_Init", m.name.value))
        .collect();
    if !bool_sensors.is_empty() {
        init_parts.push("SensorsInit".to_string());
    }
    emit_conjunction(out, "Init", &init_parts, "TRUE");

    // TypeOK
    let mut typeok_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_TypeOK", m.name.value))
        .collect();
    for s in bool_sensors {
        typeok_parts.push(format!("sensor_{s} \\in BOOLEAN"));
    }
    emit_conjunction(out, "TypeOK", &typeok_parts, "TRUE");

    // Next
    let mut next_parts: Vec<String> = machines
        .iter()
        .map(|m| format!("{}_Next", m.name.value))
        .collect();
    if !bool_sensors.is_empty() {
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
/// Parts with no TLA+ form (numeric sensors, event parameters, floats and
/// strings) are dropped only where that makes the condition *weaker*.
/// `None` means nothing useful is left, and the caller omits the guard.
///
/// This way the spec allows every behaviour the machine has, so TLC cannot
/// miss a failure. It may allow extra ones, so a counterexample should be
/// replayed with `safeguard simulate` before it is trusted.
fn tla_guard(e: &Expr, bool_sensors: &[&str]) -> Option<String> {
    match tla_exact(e, bool_sensors) {
        Some((text, Kind::Bool)) => Some(text),
        Some((_, Kind::Int)) => None,
        None => tla_weaken(e, false, bool_sensors),
    }
}

/// A condition implied by `e`, or by its negation when `negated` is set.
///
/// A conjunction may lose a side and stay implied. A disjunction may not:
/// `a || unknown` can hold while `a` is false. Negation swaps the two.
fn tla_weaken(e: &Expr, negated: bool, bool_sensors: &[&str]) -> Option<String> {
    match e {
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
            ..
        } => tla_weaken(expr, !negated, bool_sensors),
        Expr::Binary {
            op: op @ (BinaryOp::And | BinaryOp::Or),
            lhs,
            rhs,
            ..
        } => {
            let l = tla_weaken(lhs, negated, bool_sensors);
            let r = tla_weaken(rhs, negated, bool_sensors);
            if matches!(op, BinaryOp::And) != negated {
                match (l, r) {
                    (Some(l), Some(r)) => Some(format!("({l}) /\\ ({r})")),
                    (l, r) => l.or(r),
                }
            } else {
                Some(format!("({}) \\/ ({})", l?, r?))
            }
        }
        _ => match tla_exact(e, bool_sensors)? {
            (text, Kind::Bool) if negated => Some(format!("~({text})")),
            (text, Kind::Bool) => Some(text),
            (_, Kind::Int) => None,
        },
    }
}

/// TLC rejects comparisons between different kinds of value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
}

/// Translate an expression exactly, or return `None` if any part of it has
/// no TLA+ form.
fn tla_exact(e: &Expr, bool_sensors: &[&str]) -> Option<(String, Kind)> {
    match e {
        Expr::Lit(s) => match &s.value {
            Lit::Bool(true) => Some(("TRUE".to_string(), Kind::Bool)),
            Lit::Bool(false) => Some(("FALSE".to_string(), Kind::Bool)),
            Lit::Int(n) => Some((n.to_string(), Kind::Int)),
            Lit::Float(_) | Lit::Str(_) => None,
        },
        Expr::Ident(name) => bool_sensors
            .contains(&name.value.as_str())
            .then(|| (format!("sensor_{}", name.value), Kind::Bool)),
        Expr::Unary {
            op: UnaryOp::Not,
            expr,
            ..
        } => match tla_exact(expr, bool_sensors)? {
            (inner, Kind::Bool) => Some((format!("~({inner})"), Kind::Bool)),
            (_, Kind::Int) => None,
        },
        Expr::Binary { op, lhs, rhs, .. } => {
            let (l, left_kind) = tla_exact(lhs, bool_sensors)?;
            let (r, right_kind) = tla_exact(rhs, bool_sensors)?;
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
    fn non_bool_sensor_is_dropped_from_module() {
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

    /// The guard line emitted for `on E where <guard>`, if there is one.
    fn guard_line(guard: &str) -> Option<String> {
        let out = tla(&format!(
            "sensor a: bool sensor b: bool sensor n: count
             state_machine M {{ initial state S {{ on E where {guard} -> S }} }}"
        ));
        let action = out.split("M_S_E_0 ==\n").nth(1).unwrap();
        let line = action.lines().nth(1).unwrap().trim();
        (!line.contains("M_state'")).then(|| line.trim_start_matches("/\\ ").to_string())
    }

    #[test]
    fn untranslatable_parts_never_strengthen_a_guard() {
        for (guard, expected) in [
            // Dropping a side of a conjunction is safe.
            ("a && n > 5", Some("sensor_a")),
            ("!(a || n > 5)", Some("~(sensor_a)")),
            // Dropping a side of a disjunction would hide behaviour.
            ("a || n > 5", None),
            ("!(a && n > 5)", None),
            ("!(!(a || n > 5))", None),
            ("(a || n > 5) && b", Some("sensor_b")),
            ("(a && n > 5) || b", Some("(sensor_a) \\/ (sensor_b)")),
            // A partly translated operand cannot be compared.
            ("b == (a && n > 5)", None),
            // TLC rejects comparisons of a boolean with a number.
            ("a == 1", None),
            // Fully translatable guards stay exact.
            ("!(a && b)", Some("~((sensor_a) /\\ (sensor_b))")),
        ] {
            assert_eq!(guard_line(guard).as_deref(), expected, "guard `{guard}`");
        }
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
