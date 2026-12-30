//! The SG checks.
//!
//! Each `check_sgNNN` function takes the IR and returns a fresh
//! `Vec<Diagnostic>`. They are deliberately decoupled: a check never
//! suppresses or short-circuits another. A program with five distinct
//! correctness defects must produce five distinct diagnostics in one
//! compiler invocation — round-tripping is unacceptable in the
//! flight-software workflow this language is built for.
//!
//! Implementation notes:
//!
//! - Graph algorithms are taken from `petgraph` (`Dfs`, `tarjan_scc`).
//!   We never hand-roll graph traversal in safety-critical code where
//!   audited library code is available.
//! - Each check walks the IR, never the AST. The IR already
//!   normalised globals into per-state transitions with origin
//!   tagging, which is what every check needs.
//! - Spans are propagated end-to-end. Every diagnostic anchors to a
//!   specific identifier or block, not just to a state or a machine.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use petgraph::algo::tarjan_scc;
use petgraph::graph::NodeIndex;
use petgraph::visit::Dfs;

use safeguard_ir::{HandlerOrigin, Ir, Machine, Transition, TransitionTargetRef};
use safeguard_parser::ast::{
    ActionStmt, ActuatorDecl, EventParam, Expr, Lit, RequiresConstraint, Spanned,
};
use safeguard_parser::Span;

use crate::diagnostic::{Diagnostic, ErrorCode, Label, LabelStyle, Severity, Suggestion};

// ─── SG001 — completeness ─────────────────────────────────────────────

/// Machine-wide events — events handled *locally* by two or more
/// states — must be explicitly handled in every state, either by a
/// real transition or by `unhandled`. Single-state events stay
/// state-scoped; we don't force every state to acknowledge events
/// that are clearly state-specific by design.
///
/// The "two or more" threshold captures the engineering insight that
/// underpins SG001: an event handled in just one state can reasonably
/// be considered state-local (e.g. `BlinkerTimeout` only makes sense
/// in the `Signalling` state of a lane-change machine), whereas an
/// event handled in multiple states is, by the author's own evidence,
/// part of the machine's universal vocabulary — and missing it
/// anywhere else is the kind of latent bug SG001 exists to surface.
///
/// Globals don't enter the threshold count (their origin is
/// `HandlerOrigin::Global`), but they do count as covering an event
/// for the per-state check, because every state inherits them.
pub(crate) fn check_sg001(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        // 1. Count how many states locally handle each event.
        let mut local_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for nx in m.graph.node_indices() {
            let mut seen_here: BTreeSet<&str> = BTreeSet::new();
            for t in &m.state(nx).transitions {
                if matches!(t.origin, HandlerOrigin::Local) {
                    seen_here.insert(t.event.value.as_str());
                }
            }
            for e in seen_here {
                *local_counts.entry(e).or_insert(0) += 1;
            }
        }
        let machine_wide: BTreeSet<&str> = local_counts
            .iter()
            .filter(|(_, &n)| n >= 2)
            .map(|(e, _)| *e)
            .collect();

        // 2. For each machine-wide event, every state must cover it
        // (locally or through an inherited global).
        for nx in m.graph.node_indices() {
            let state = m.state(nx);
            let covered: BTreeSet<&str> = state
                .transitions
                .iter()
                .map(|t| t.event.value.as_str())
                .collect();
            for event in &machine_wide {
                if covered.contains(event) {
                    continue;
                }
                diags.push(Diagnostic {
                    code: ErrorCode::SG001,
                    severity: Severity::Error,
                    message: format!(
                        "state `{}` does not handle event `{}`",
                        state.name.value, event
                    ),
                    labels: vec![Label {
                        style: LabelStyle::Primary,
                        span: state.name.span.clone(),
                        message: format!("missing `on {event}` handler"),
                    }],
                    notes: std::iter::once(format!(
                        "`{event}` is handled by other states of machine `{}`; \
                         every state must transition on it or mark it `unhandled`",
                        m.name.value
                    ))
                    .chain(scenario(m, nx).map(|path| {
                        format!("to see it happen: {path}, then `{event}` has no handler")
                    }))
                    .collect(),
                    suggestion: Some(Suggestion {
                        span: state.span.clone(),
                        message: "add an explicit handler to acknowledge \
                                      this event is intentional"
                            .to_string(),
                        replacement: format!("on {event} -> unhandled"),
                    }),
                });
            }
        }
    }
    diags
}

// ─── SG002 — reachability ─────────────────────────────────────────────

/// Every state must be reachable from the initial state via some
/// sequence of transitions. Anything else is dead code — and dead code
/// in flight software has a habit of becoming live again under
/// unexpected inputs.
pub(crate) fn check_sg002(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        let Some(initial) = m.initial else {
            continue; // SG006/SG007 handle the no/many-initial cases.
        };
        let mut dfs = Dfs::new(&m.graph, initial);
        let mut reached: HashSet<NodeIndex> = HashSet::new();
        while let Some(nx) = dfs.next(&m.graph) {
            reached.insert(nx);
        }
        for nx in m.graph.node_indices() {
            if reached.contains(&nx) {
                continue;
            }
            let state = m.state(nx);
            diags.push(Diagnostic {
                code: ErrorCode::SG002,
                severity: Severity::Error,
                message: format!(
                    "state `{}` is unreachable from initial state `{}`",
                    state.name.value,
                    m.state(initial).name.value
                ),
                labels: vec![Label {
                    style: LabelStyle::Primary,
                    span: state.name.span.clone(),
                    message: "no transition sequence reaches this state".to_string(),
                }],
                notes: vec![],
                suggestion: None,
            });
        }
    }
    diags
}

// ─── SG003 — undefined state references ───────────────────────────────

/// A transition target must name a state declared inside the
/// containing machine. The IR already separates resolved targets from
/// undefined ones; this check just walks them out.
pub(crate) fn check_sg003(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            for t in &m.state(nx).transitions {
                let TransitionTargetRef::Undefined(name) = &t.target else {
                    continue;
                };
                let suggestion = nearest_state_name(&name.value, m);
                let notes = match suggestion {
                    Some(near) => vec![format!("did you mean `{near}`?")],
                    None => vec![],
                };
                diags.push(Diagnostic {
                    code: ErrorCode::SG003,
                    severity: Severity::Error,
                    message: format!(
                        "transition target `{}` is not a state in machine `{}`",
                        name.value, m.name.value
                    ),
                    labels: vec![Label {
                        style: LabelStyle::Primary,
                        span: name.span.clone(),
                        message: format!("no state named `{}` is declared here", name.value),
                    }],
                    notes,
                    suggestion: None,
                });
            }
        }
    }
    diags
}

/// Levenshtein-style "did you mean" suggestion. Returns the closest
/// declared state name if it is within edit distance 2, else `None`.
fn nearest_state_name(needle: &str, m: &Machine) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for name in m.state_index.keys() {
        let d = edit_distance(needle, name);
        if d <= 2 && best.as_ref().map_or(true, |(b, _)| d < *b) {
            best = Some((d, name.clone()));
        }
    }
    best.map(|(_, n)| n)
}

/// Small iterative Levenshtein. Good enough for ten-state machines —
/// we never call it more than once per undefined reference.
fn edit_distance(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    let (n, mut prev) = (av.len(), (0..=bv.len()).collect::<Vec<_>>());
    let mut curr = vec![0; bv.len() + 1];
    for i in 1..=n {
        curr[0] = i;
        for j in 1..=bv.len() {
            let cost = if av[i - 1] == bv[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bv.len()]
}

// ─── SG004 — requires type must match sensor type ─────────────────────

/// Every `requires` clause is type-checked against its sensor:
/// a `Range` constraint must end with the sensor's declared type;
/// a `Bool` constraint requires the sensor to be `bool`. References
/// to sensors that were never declared are also flagged here.
pub(crate) fn check_sg004(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let sensor_types: BTreeMap<&str, &Spanned<String>> = ir
        .sensors
        .iter()
        .map(|s| (s.name.value.as_str(), &s.ty))
        .collect();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            for req in &m.state(nx).requires {
                let Some(sensor_ty) = sensor_types.get(req.sensor.value.as_str()) else {
                    diags.push(Diagnostic {
                        code: ErrorCode::SG004,
                        severity: Severity::Error,
                        message: format!(
                            "`requires` clause refers to unknown sensor `{}`",
                            req.sensor.value
                        ),
                        labels: vec![Label {
                            style: LabelStyle::Primary,
                            span: req.sensor.span.clone(),
                            message: format!("`{}` is not declared as a sensor", req.sensor.value),
                        }],
                        notes: vec![],
                        suggestion: None,
                    });
                    continue;
                };
                match &req.constraint {
                    RequiresConstraint::Range { type_name, .. } => {
                        if type_name.value != sensor_ty.value {
                            diags.push(Diagnostic {
                                code: ErrorCode::SG004,
                                severity: Severity::Error,
                                message: format!(
                                    "`requires` range type `{}` does not match sensor `{}` \
                                     (declared `{}`)",
                                    type_name.value, req.sensor.value, sensor_ty.value
                                ),
                                labels: vec![
                                    Label {
                                        style: LabelStyle::Primary,
                                        span: type_name.span.clone(),
                                        message: format!("expected `{}`", sensor_ty.value),
                                    },
                                    Label {
                                        style: LabelStyle::Secondary,
                                        span: sensor_ty.span.clone(),
                                        message: format!(
                                            "sensor declared `{}` here",
                                            sensor_ty.value
                                        ),
                                    },
                                ],
                                notes: vec![],
                                suggestion: None,
                            });
                        }
                    }
                    RequiresConstraint::Bool(b) => {
                        if sensor_ty.value != "bool" {
                            diags.push(Diagnostic {
                                code: ErrorCode::SG004,
                                severity: Severity::Error,
                                message: format!(
                                    "`requires` bool constraint cannot apply to sensor `{}` \
                                     (declared `{}`)",
                                    req.sensor.value, sensor_ty.value
                                ),
                                labels: vec![
                                    Label {
                                        style: LabelStyle::Primary,
                                        span: b.span.clone(),
                                        message: "boolean constraint used on non-bool sensor"
                                            .to_string(),
                                    },
                                    Label {
                                        style: LabelStyle::Secondary,
                                        span: sensor_ty.span.clone(),
                                        message: format!(
                                            "sensor declared `{}` here",
                                            sensor_ty.value
                                        ),
                                    },
                                ],
                                notes: vec![],
                                suggestion: None,
                            });
                        }
                    }
                }
            }
        }
    }
    diags
}

// ─── SG005 — guard sensor coverage ────────────────────────────────────

/// Every sensor read inside a `where` guard must appear in the
/// containing state's `requires` block. Without this rule, a guard
/// could silently observe a sensor whose valid range was never
/// constrained — exactly the kind of latent assumption that produces
/// the kind of bug Safeguard exists to prevent.
pub(crate) fn check_sg005(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let sensor_names: BTreeSet<&str> = ir.sensors.iter().map(|s| s.name.value.as_str()).collect();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            let state = m.state(nx);
            let required: BTreeSet<&str> = state
                .requires
                .iter()
                .map(|r| r.sensor.value.as_str())
                .collect();
            for t in &state.transitions {
                // Globals apply machine-wide; per-state `requires`
                // can't sensibly cover them.
                if t.origin == HandlerOrigin::Global {
                    continue;
                }
                let event_params: BTreeSet<&str> = t
                    .event_params
                    .iter()
                    .map(|p| p.name.value.as_str())
                    .collect();

                let mut guards: Vec<&Expr> = Vec::new();
                if let Some(g) = &t.guard {
                    guards.push(g);
                }
                for p in &t.event_params {
                    if let Some(g) = &p.guard {
                        guards.push(g);
                    }
                }
                let mut idents: Vec<&Spanned<String>> = Vec::new();
                for g in guards {
                    collect_idents(g, &mut idents);
                }
                for id in idents {
                    if event_params.contains(id.value.as_str()) {
                        continue; // event-parameter reference is fine
                    }
                    if !sensor_names.contains(id.value.as_str()) {
                        continue; // unknown name: SG010 reports it
                    }
                    if required.contains(id.value.as_str()) {
                        continue;
                    }
                    diags.push(Diagnostic {
                        code: ErrorCode::SG005,
                        severity: Severity::Error,
                        message: format!(
                            "guard reads sensor `{}` which is not in state `{}`'s \
                             `requires` block",
                            id.value, state.name.value
                        ),
                        labels: vec![Label {
                            style: LabelStyle::Primary,
                            span: id.span.clone(),
                            message: format!("sensor `{}` not constrained here", id.value),
                        }],
                        notes: vec![format!(
                            "add a `requires` entry for `{}` so the verifier knows \
                             the value range this guard depends on",
                            id.value
                        )],
                        suggestion: None,
                    });
                }
            }
        }
    }
    diags
}

fn collect_idents<'a>(e: &'a Expr, out: &mut Vec<&'a Spanned<String>>) {
    match e {
        Expr::Lit(_) => {}
        Expr::Ident(s) => out.push(s),
        Expr::Unary { expr, .. } => collect_idents(expr, out),
        Expr::Binary { lhs, rhs, .. } => {
            collect_idents(lhs, out);
            collect_idents(rhs, out);
        }
    }
}

// ─── SG006 / SG007 — initial-state cardinality ────────────────────────

/// A state machine must declare exactly one `initial state`. Zero is
/// SG006, more than one is SG007. The IR's `initial` field is `None`
/// in both error cases, so we re-walk the graph nodes here to
/// distinguish them.
pub(crate) fn check_sg006_sg007(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        if m.graph.node_count() == 0 {
            continue; // empty machine — different problem if anything
        }
        let initials: Vec<NodeIndex> = m
            .graph
            .node_indices()
            .filter(|nx| m.state(*nx).is_initial)
            .collect();

        match initials.len() {
            0 => {
                diags.push(Diagnostic {
                    code: ErrorCode::SG006,
                    severity: Severity::Error,
                    message: format!("state machine `{}` has no `initial state`", m.name.value),
                    labels: vec![Label {
                        style: LabelStyle::Primary,
                        span: m.name.span.clone(),
                        message: "this machine never declares an initial state".to_string(),
                    }],
                    notes: vec!["exactly one state must be declared `initial state` so the \
                         generated FSM has a defined entry point"
                        .to_string()],
                    suggestion: None,
                });
            }
            1 => {}
            _ => {
                // SG007: the first initial is the secondary label; every
                // subsequent `initial` gets its own primary-label diagnostic.
                let first = m.state(initials[0]);
                let first_kw = first.initial_kw_span.clone();
                for &ix in &initials[1..] {
                    let s = m.state(ix);
                    let mut labels = vec![Label {
                        style: LabelStyle::Primary,
                        span: s
                            .initial_kw_span
                            .clone()
                            .unwrap_or_else(|| s.name.span.clone()),
                        message: format!("`{}` is also marked initial", s.name.value),
                    }];
                    if let Some(kw) = &first_kw {
                        labels.push(Label {
                            style: LabelStyle::Secondary,
                            span: kw.clone(),
                            message: format!(
                                "first initial state `{}` declared here",
                                first.name.value
                            ),
                        });
                    }
                    diags.push(Diagnostic {
                        code: ErrorCode::SG007,
                        severity: Severity::Error,
                        message: format!(
                            "state machine `{}` has multiple initial states",
                            m.name.value
                        ),
                        labels,
                        notes: vec![
                            "only one state may be declared `initial state`; remove the \
                             keyword from all but one"
                                .to_string(),
                        ],
                        suggestion: None,
                    });
                }
            }
        }
    }
    diags
}

// ─── SG008 — actuator argument arity / types ──────────────────────────

/// Every `do actuator(...)` call is type-checked against the
/// actuator's declared parameters. Both arity mismatches and per-arg
/// type mismatches are reported under SG008.
pub(crate) fn check_sg008(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let actuators: BTreeMap<&str, &ActuatorDecl> = ir
        .actuators
        .iter()
        .map(|a| (a.name.value.as_str(), a))
        .collect();
    let sensors: BTreeMap<&str, &str> = ir
        .sensors
        .iter()
        .map(|s| (s.name.value.as_str(), s.ty.value.as_str()))
        .collect();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            let state = m.state(nx);
            // Collect every (action, event-param scope) tuple in this state.
            let mut actions: Vec<(&ActionStmt, &[EventParam])> = Vec::new();
            for a in &state.entry_actions {
                actions.push((a, &[]));
            }
            for a in &state.exit_actions {
                actions.push((a, &[]));
            }
            for t in &state.transitions {
                for a in &t.actions {
                    actions.push((a, t.event_params.as_slice()));
                }
            }
            for (action, scope) in actions {
                let Some(actuator) = actuators.get(action.actuator.value.as_str()) else {
                    continue;
                };
                if action.args.len() != actuator.params.len() {
                    diags.push(Diagnostic {
                        code: ErrorCode::SG008,
                        severity: Severity::Error,
                        message: format!(
                            "actuator `{}` expects {} argument{}, got {}",
                            actuator.name.value,
                            actuator.params.len(),
                            if actuator.params.len() == 1 { "" } else { "s" },
                            action.args.len()
                        ),
                        labels: vec![Label {
                            style: LabelStyle::Primary,
                            span: action.span.clone(),
                            message: "wrong number of arguments".to_string(),
                        }],
                        notes: vec![],
                        suggestion: None,
                    });
                    continue;
                }
                for (i, arg) in action.args.iter().enumerate() {
                    let expected = &actuator.params[i].ty;
                    let Some(actual) = infer_type(arg, &sensors, scope) else {
                        continue; // unknowable — don't make things up
                    };
                    if types_match(&expected.value, &actual) {
                        continue;
                    }
                    diags.push(Diagnostic {
                        code: ErrorCode::SG008,
                        severity: Severity::Error,
                        message: format!(
                            "argument {} to actuator `{}` has type `{}`, expected `{}`",
                            i + 1,
                            actuator.name.value,
                            actual,
                            expected.value
                        ),
                        labels: vec![
                            Label {
                                style: LabelStyle::Primary,
                                span: arg.span().clone(),
                                message: format!("found `{actual}`"),
                            },
                            Label {
                                style: LabelStyle::Secondary,
                                span: expected.span.clone(),
                                message: format!("parameter declared `{}` here", expected.value),
                            },
                        ],
                        notes: vec![],
                        suggestion: None,
                    });
                }
            }
        }
    }
    diags
}

/// Infer the nominal type of an expression. Literals map to canonical
/// types (`bool`, `int`, `float`, `string`); identifiers look up
/// against the sensor table, falling back to the per-transition event
/// parameter scope. Logical/comparison operators always produce
/// `bool`. `None` means "we genuinely don't know" — used when the
/// identifier is undeclared, in which case SG008 stays silent rather
/// than emitting a misleading mismatch.
fn infer_type(
    e: &Expr,
    sensors: &BTreeMap<&str, &str>,
    event_params: &[EventParam],
) -> Option<String> {
    match e {
        Expr::Lit(s) => Some(
            match &s.value {
                Lit::Bool(_) => "bool",
                Lit::Int(_) => "int",
                Lit::Float(_) => "float",
                Lit::Str(_) => "string",
            }
            .to_string(),
        ),
        Expr::Ident(s) => {
            if let Some(ev) = event_params.iter().find(|p| p.name.value == s.value) {
                Some(ev.ty.value.clone())
            } else {
                sensors.get(s.value.as_str()).map(|t| (*t).to_string())
            }
        }
        Expr::Unary { .. } | Expr::Binary { .. } => Some("bool".to_string()),
    }
}

/// Nominal type compatibility, with one ergonomic relaxation: an `int`
/// or `float` literal is accepted wherever a user-defined numeric type
/// (anything not in {bool, string, int, float}) is expected. Without
/// this, `do set_speed(30)` would be rejected even though `30` is a
/// perfectly fine `speed_kph` reading from a human author's point of
/// view.
fn types_match(expected: &str, actual: &str) -> bool {
    if expected == actual {
        return true;
    }
    let canonical = matches!(expected, "bool" | "string" | "int" | "float");
    !canonical && (actual == "int" || actual == "float")
}

// ─── SG009 — deadlock SCCs ────────────────────────────────────────────

/// A *terminal trap* is a strongly-connected component with no edge
/// leaving it (it's a sink in the condensation) that does not contain
/// the initial state. Once the FSM enters a terminal trap it can
/// never reach the initial state again — that is the canonical
/// deadlock.
///
/// We deliberately do **not** flag every state from which the initial
/// state is unreachable. Upstream states (e.g. the elevator's
/// `MovingUp`, which leads only into the door-cycle trap) are
/// resolved automatically once the sink trap is fixed. Reporting them
/// would multiply the diagnostic count without offering distinct
/// fixes. The terminal trap is the actionable root cause.
pub(crate) fn check_sg009(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        let Some(initial) = m.initial else {
            continue;
        };
        let sccs = tarjan_scc(&m.graph);
        for scc in sccs {
            let members: HashSet<NodeIndex> = scc.iter().copied().collect();
            if members.contains(&initial) {
                continue; // initial state is, by definition, not trapped
            }
            // Terminal iff no member of the SCC has an outgoing edge
            // to a node outside the SCC.
            let is_terminal = !scc
                .iter()
                .any(|&n| m.graph.neighbors(n).any(|nb| !members.contains(&nb)));
            if !is_terminal {
                continue;
            }
            // Sort by source span so the primary label sits on the
            // first-declared trapped state.
            let mut ordered: Vec<NodeIndex> = scc;
            ordered.sort_by_key(|n| m.state(*n).name.span.start);
            let primary = m.state(ordered[0]);
            let mut labels = vec![Label {
                style: LabelStyle::Primary,
                span: primary.name.span.clone(),
                message: format!(
                    "no transition from this state leads back to `{}`",
                    m.state(initial).name.value
                ),
            }];
            for &n in &ordered[1..] {
                let s = m.state(n);
                labels.push(Label {
                    style: LabelStyle::Secondary,
                    span: s.name.span.clone(),
                    message: format!("also trapped: `{}`", s.name.value),
                });
            }
            let names: Vec<String> = ordered
                .iter()
                .map(|n| format!("`{}`", m.state(*n).name.value))
                .collect();
            let many = ordered.len() > 1;
            diags.push(Diagnostic {
                code: ErrorCode::SG009,
                severity: Severity::Error,
                message: format!(
                    "deadlock: state{} {} cannot reach the initial state `{}`",
                    if many { "s" } else { "" },
                    names.join(", "),
                    m.state(initial).name.value
                ),
                labels,
                notes: std::iter::once(format!(
                    "no transition leaves this strongly-connected component, \
                     and none of its states can reach `{}` again",
                    m.state(initial).name.value
                ))
                .chain(
                    ordered
                        .iter()
                        .filter_map(|n| scenario(m, *n))
                        .min_by_key(String::len)
                        .map(|path| format!("to see it happen: {path}")),
                )
                .collect(),
                suggestion: None,
            });
        }
    }
    diags
}

/// The shortest way into a state, written as `Start --Event--> Next`.
fn scenario(m: &Machine, target: NodeIndex) -> Option<String> {
    let start = m.state(m.initial?).name.value.clone();
    Some(
        m.path_from_initial(target)?
            .into_iter()
            .fold(start, |text, (event, state)| {
                format!("{text} --{event}--> {}", m.state(state).name.value)
            }),
    )
}

/// Shorthand for the checks below, which all report one primary label.
fn error(code: ErrorCode, message: String, at: &Span, label: String) -> Diagnostic {
    Diagnostic {
        code,
        severity: Severity::Error,
        message,
        labels: vec![Label {
            style: LabelStyle::Primary,
            span: at.clone(),
            message: label,
        }],
        notes: vec![],
        suggestion: None,
    }
}

// ─── SG010 — undeclared names ─────────────────────────────────────────

/// Guards may read sensors and the event's own parameters; actions may call
/// declared actuators. Any other name is a typo. Without this check it
/// passes verification and only fails later, in the C compiler.
pub(crate) fn check_sg010(ir: &Ir) -> Vec<Diagnostic> {
    let sensors: Vec<&str> = ir.sensors.iter().map(|s| s.name.value.as_str()).collect();
    let actuators: Vec<&str> = ir.actuators.iter().map(|a| a.name.value.as_str()).collect();
    let mut diags = Vec::new();

    let mut check_names = |exprs: Vec<&Expr>, params: &[EventParam]| {
        let mut idents = Vec::new();
        for e in exprs {
            collect_idents(e, &mut idents);
        }
        let known: Vec<&str> = params
            .iter()
            .map(|p| p.name.value.as_str())
            .chain(sensors.iter().copied())
            .collect();
        for id in idents {
            if !known.contains(&id.value.as_str()) {
                diags.push(undeclared(id, "sensor or event parameter", &known));
            }
        }
    };
    let mut calls: Vec<&ActionStmt> = Vec::new();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            let state = m.state(nx);
            for a in state.entry_actions.iter().chain(&state.exit_actions) {
                check_names(a.args.iter().collect(), &[]);
                calls.push(a);
            }
            for t in &state.transitions {
                let guards = t.event_params.iter().filter_map(|p| p.guard.as_ref());
                let args = t.actions.iter().flat_map(|a| &a.args);
                check_names(
                    t.guard.iter().chain(guards).chain(args).collect(),
                    &t.event_params,
                );
                calls.extend(&t.actions);
            }
        }
    }
    for call in calls {
        if !actuators.contains(&call.actuator.value.as_str()) {
            diags.push(undeclared(&call.actuator, "actuator", &actuators));
        }
    }
    diags
}

fn undeclared(id: &Spanned<String>, kind: &str, known: &[&str]) -> Diagnostic {
    let mut d = error(
        ErrorCode::SG010,
        format!("`{}` is not a declared {kind}", id.value),
        &id.span,
        "unknown name".to_string(),
    );
    let nearest = known
        .iter()
        .map(|k| (edit_distance(&id.value, k), *k))
        .filter(|(distance, _)| *distance <= 2)
        .min();
    if let Some((_, name)) = nearest {
        d.notes.push(format!("did you mean `{name}`?"));
    }
    d
}

// ─── SG011 — duplicate declarations ───────────────────────────────────

/// Two declarations with one name leave it unclear which is meant, and
/// produce C that does not compile.
pub(crate) fn check_sg011(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = duplicates("sensor", ir.sensors.iter().map(|s| &s.name));
    diags.extend(duplicates("actuator", ir.actuators.iter().map(|a| &a.name)));
    diags.extend(duplicates(
        "state machine",
        ir.machines.iter().map(|m| &m.name),
    ));
    for m in &ir.machines {
        diags.extend(duplicates(
            "state",
            m.graph.node_indices().map(|nx| &m.state(nx).name),
        ));
    }
    diags
}

fn duplicates<'a>(kind: &str, names: impl Iterator<Item = &'a Spanned<String>>) -> Vec<Diagnostic> {
    let mut first: BTreeMap<&str, &Spanned<String>> = BTreeMap::new();
    let mut diags = Vec::new();
    for name in names {
        let Some(original) = first.get(name.value.as_str()) else {
            first.insert(&name.value, name);
            continue;
        };
        let mut d = error(
            ErrorCode::SG011,
            format!("{kind} `{}` is declared twice", name.value),
            &name.span,
            "declared again here".to_string(),
        );
        d.labels.push(Label {
            style: LabelStyle::Secondary,
            span: original.span.clone(),
            message: "first declared here".to_string(),
        });
        diags.push(d);
    }
    diags
}

// ─── SG012 — handlers that can never run ──────────────────────────────

/// Handlers for one event are tried in source order. Anything after an
/// unconditional one is dead, which usually means a guarded special case was
/// written below the general case that hides it.
pub(crate) fn check_sg012(ir: &Ir) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for m in &ir.machines {
        for nx in m.graph.node_indices() {
            let mut always: BTreeMap<&str, &Transition> = BTreeMap::new();
            for t in &m.state(nx).transitions {
                let event = t.event.value.as_str();
                if let Some(earlier) = always.get(event) {
                    let mut d = error(
                        ErrorCode::SG012,
                        format!("this handler for `{event}` can never run"),
                        &t.event.span,
                        "never reached".to_string(),
                    );
                    d.labels.push(Label {
                        style: LabelStyle::Secondary,
                        span: earlier.event.span.clone(),
                        message: "this handler always runs first".to_string(),
                    });
                    d.notes
                        .push("move the guarded handler above the unguarded one".to_string());
                    diags.push(d);
                } else if t.guard.is_none() && t.event_params.iter().all(|p| p.guard.is_none()) {
                    always.insert(event, t);
                }
            }
        }
    }
    diags
}

// ─── SG013 — consistent event parameters ──────────────────────────────

/// An event carries one payload, so its parameters must agree wherever they
/// are named. A handler that ignores the payload may leave them out.
pub(crate) fn check_sg013(ir: &Ir) -> Vec<Diagnostic> {
    let signature = |t: &Transition| -> Vec<(String, String)> {
        t.event_params
            .iter()
            .map(|p| (p.name.value.clone(), p.ty.value.clone()))
            .collect()
    };
    let mut diags = Vec::new();
    for m in &ir.machines {
        let mut first: BTreeMap<&str, &Transition> = BTreeMap::new();
        for nx in m.graph.node_indices() {
            for t in &m.state(nx).transitions {
                if t.event_params.is_empty() {
                    continue;
                }
                let original = *first.entry(t.event.value.as_str()).or_insert(t);
                if signature(original) != signature(t) {
                    let mut d = error(
                        ErrorCode::SG013,
                        format!(
                            "event `{}` is given different parameters in different handlers",
                            t.event.value
                        ),
                        &t.event.span,
                        "parameters differ here".to_string(),
                    );
                    d.labels.push(Label {
                        style: LabelStyle::Secondary,
                        span: original.event.span.clone(),
                        message: "first used with these parameters".to_string(),
                    });
                    diags.push(d);
                }
            }
        }
    }
    diags
}
