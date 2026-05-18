//! Graphviz DOT generator for Safeguard.
//!
//! [`render`] takes an [`Ir`] and returns a self-contained `digraph`
//! document. The CLI writes the string to a `.dot` file; the dashboard
//! pipes it through `@hpcc-js/wasm` in the browser to draw the same SVG
//! that `dot -Tsvg` would produce on the command line. One renderer, two
//! delivery channels.
//!
//! ## Visual language
//!
//! - Each state machine is a `subgraph cluster_<idx>` with the machine
//!   name as its title. Multi-machine programs render as labeled
//!   side-by-side boxes; the verifier and the diagram agree on shape.
//! - The initial state is drawn as a green `doublecircle`, anchored by a
//!   small green point to the left of it. This mirrors the UML start-
//!   pseudostate convention.
//! - Local transitions are solid arrows. Globals (folded into every
//!   state by the IR) are dashed — at a glance, the reader can see which
//!   transitions are state-specific and which are inherited from the
//!   machine-wide block.
//! - Edge labels carry the event name and, if there is a guard, the
//!   guard expression in square brackets: `GapClear [blind_spot_clear
//!   && gap_sufficient]`.
//! - Targets that fail to resolve (the IR's [`TransitionTargetRef::Undefined`])
//!   are drawn as red dashed arrows to a red dashed stub node. The
//!   verifier emits SG006 for the same condition; the diagram surfaces
//!   it visually so a reviewer scanning the SVG can spot the dangling
//!   reference without reading the diagnostics list.
//! - `unhandled` targets create no edge. They are explicit terminators;
//!   the diagram stays clean.
//!
//! ## Why no errors
//!
//! Rendering is total. A program that built an [`Ir`] always renders to
//! valid DOT — there is no error path, so [`render`] returns `String`,
//! not `Result<String, _>`. Mis-typed sensors, missing handlers, and the
//! other defects the verifier catches do not stop the diagram from
//! drawing; that is the point of having a diagram at all.

use std::fmt::Write;

use safeguard_ir::{HandlerOrigin, Ir, Machine, Transition, TransitionTargetRef};
use safeguard_parser::ast::{BinaryOp, Expr, Lit, UnaryOp};

/// Render a whole [`Ir`] as one Graphviz DOT document.
///
/// The result is deterministic: identical inputs produce byte-identical
/// output, so snapshot-based regression tests in the workspace remain
/// stable.
pub fn render(ir: &Ir) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "digraph Safeguard {{");
    let _ = writeln!(out, "  rankdir=LR;");
    let _ = writeln!(out, "  compound=true;");
    let _ = writeln!(out, "  node [fontname=\"Helvetica\"];");
    let _ = writeln!(out, "  edge [fontname=\"Helvetica\", fontsize=10];");

    for (idx, m) in ir.machines.iter().enumerate() {
        render_machine(&mut out, m, idx);
    }

    let _ = writeln!(out, "}}");
    out
}

/// Render one machine as a `subgraph cluster_*` block. The numeric
/// prefix keeps node IDs unique across machines without depending on
/// user-controlled state names being valid DOT identifiers.
fn render_machine(out: &mut String, m: &Machine, machine_idx: usize) {
    let prefix = format!("m{machine_idx}");
    let _ = writeln!(out, "  subgraph cluster_{prefix} {{");
    let _ = writeln!(out, "    label = \"{}\";", dot_escape(&m.name.value));
    let _ = writeln!(out, "    style = rounded;");
    let _ = writeln!(out, "    color = \"#94a3b8\";");

    // UML-style start pseudostate, only when an initial state exists.
    // If the verifier flagged the machine for SG006 (no initial), there
    // is nothing to anchor the arrow to.
    if m.initial.is_some() {
        let _ = writeln!(
            out,
            "    {prefix}__start [shape=point, width=0.15, color=\"#22c55e\"];"
        );
    }

    // State nodes. We index by NodeIndex.index() rather than state name
    // so two states with the same name (a verifier error, not an IR
    // error) still produce distinct nodes.
    for nx in m.graph.node_indices() {
        let s = m.state(nx);
        let id = format!("{prefix}_s{}", nx.index());
        let (shape, fill) = if s.is_initial {
            ("doublecircle", "#dcfce7")
        } else {
            ("circle", "#ffffff")
        };
        let _ = writeln!(
            out,
            "    {id} [label=\"{}\", shape={shape}, style=filled, fillcolor=\"{fill}\"];",
            dot_escape(&s.name.value),
        );
    }

    if let Some(init) = m.initial {
        let _ = writeln!(
            out,
            "    {prefix}__start -> {prefix}_s{};",
            init.index(),
        );
    }

    // Transitions. Each state's effective transition list already has
    // globals folded in with the correct origin, so a single walk
    // produces every visible edge — no separate pass over `m.globals`.
    let mut undef_counter = 0usize;
    for nx in m.graph.node_indices() {
        let src_id = format!("{prefix}_s{}", nx.index());
        for t in &m.state(nx).transitions {
            match &t.target {
                TransitionTargetRef::State(target_ix) => {
                    let dst_id = format!("{prefix}_s{}", target_ix.index());
                    emit_resolved_edge(out, &src_id, &dst_id, t);
                }
                TransitionTargetRef::Unhandled(_) => {
                    // Explicit terminator. Drawing an edge here would
                    // imply a transition to a sink state, which is not
                    // what `unhandled` means.
                }
                TransitionTargetRef::Undefined(name) => {
                    let stub_id = format!("{prefix}_undef{undef_counter}");
                    undef_counter += 1;
                    let _ = writeln!(
                        out,
                        "    {stub_id} [label=\"?{}\", shape=octagon, color=\"#dc2626\", fontcolor=\"#dc2626\", style=dashed];",
                        dot_escape(&name.value),
                    );
                    emit_undefined_edge(out, &src_id, &stub_id, t);
                }
            }
        }
    }

    let _ = writeln!(out, "  }}");
}

/// Emit a normal resolved-target edge. Local handlers are solid; globals
/// are dashed.
fn emit_resolved_edge(out: &mut String, src: &str, dst: &str, t: &Transition) {
    let style = match t.origin {
        HandlerOrigin::Local  => "solid",
        HandlerOrigin::Global => "dashed",
    };
    let _ = writeln!(
        out,
        "    {src} -> {dst} [label=\"{}\", style={style}];",
        dot_escape(&edge_label(t)),
    );
}

/// Emit a red dashed edge into a red stub node for unresolved targets.
fn emit_undefined_edge(out: &mut String, src: &str, dst: &str, t: &Transition) {
    let _ = writeln!(
        out,
        "    {src} -> {dst} [label=\"{}\", color=\"#dc2626\", fontcolor=\"#dc2626\", style=dashed];",
        dot_escape(&edge_label(t)),
    );
}

/// Build an edge label: `Event` or `Event [guard]`. Event parameters are
/// summarised as `Event(p1, p2)` when present.
fn edge_label(t: &Transition) -> String {
    let mut label = t.event.value.clone();
    if !t.event_params.is_empty() {
        label.push('(');
        for (i, p) in t.event_params.iter().enumerate() {
            if i > 0 {
                label.push_str(", ");
            }
            label.push_str(&p.name.value);
        }
        label.push(')');
    }
    if let Some(g) = &t.guard {
        label.push_str(" [");
        label.push_str(&pretty_expr(g));
        label.push(']');
    }
    label
}

/// Render an expression in Rust-like syntax. Used only for guard labels
/// — the generator never needs the type information that the verifier
/// computes for SG004 / SG008.
fn pretty_expr(e: &Expr) -> String {
    match e {
        Expr::Lit(lit) => match &lit.value {
            Lit::Bool(b)  => b.to_string(),
            Lit::Int(i)   => i.to_string(),
            Lit::Float(f) => format!("{f}"),
            Lit::Str(s)   => format!("\"{s}\""),
        },
        Expr::Ident(s) => s.value.clone(),
        Expr::Unary { op, expr, .. } => match op {
            UnaryOp::Not => format!("!{}", pretty_expr(expr)),
        },
        Expr::Binary { op, lhs, rhs, .. } => {
            let sym = match op {
                BinaryOp::And => "&&",
                BinaryOp::Or  => "||",
                BinaryOp::Eq  => "==",
                BinaryOp::Neq => "!=",
                BinaryOp::Lt  => "<",
                BinaryOp::Le  => "<=",
                BinaryOp::Gt  => ">",
                BinaryOp::Ge  => ">=",
            };
            format!("{} {sym} {}", pretty_expr(lhs), pretty_expr(rhs))
        }
    }
}

/// Escape a string for use inside a DOT `"..."` literal.
///
/// DOT's lexer treats `"` and `\` as special, and `\n` is the
/// label-internal newline. Anything else passes through verbatim — DOT
/// labels are UTF-8 and Graphviz handles non-ASCII fine.
fn dot_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"'  => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            _    => out.push(c),
        }
    }
    out
}

// ─── Unit tests ───────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use safeguard_parser::parse;

    fn dot(src: &str) -> String {
        let program = parse(src).expect("test source must parse");
        let ir      = Ir::from_program(&program);
        render(&ir)
    }

    #[test]
    fn empty_program_produces_valid_digraph() {
        let out = dot("");
        assert!(out.starts_with("digraph Safeguard {"));
        assert!(out.trim_end().ends_with('}'));
    }

    #[test]
    fn three_state_traffic_light_has_three_nodes_and_three_edges() {
        let out = dot(r#"
            state_machine TrafficLight {
                initial state Red    { on Timer -> Green  }
                state         Green  { on Timer -> Yellow }
                state         Yellow { on Timer -> Red    }
            }
        "#);
        // Three state nodes are emitted with `circle` or `doublecircle`.
        let node_count = out.matches("shape=circle").count()
            + out.matches("shape=doublecircle").count();
        assert_eq!(node_count, 3, "expected 3 state nodes:\n{out}");
        // Three labeled "Timer" edges.
        assert_eq!(out.matches("label=\"Timer\"").count(), 3);
        // The initial state is the green doublecircle.
        assert!(out.contains("shape=doublecircle"));
    }

    #[test]
    fn initial_state_has_start_pseudostate_arrow() {
        let out = dot(r#"
            state_machine T {
                initial state A { on E -> A }
            }
        "#);
        assert!(out.contains("m0__start [shape=point"));
        assert!(out.contains("m0__start -> m0_s0;"));
    }

    #[test]
    fn machine_without_initial_omits_start_arrow() {
        // Two non-initial states; the verifier will trip SG006, but the
        // diagram still renders cleanly.
        let out = dot(r#"
            state_machine T {
                state A { on E -> B }
                state B { on E -> A }
            }
        "#);
        assert!(!out.contains("__start"), "no initial state ⇒ no start arrow");
    }

    #[test]
    fn global_handlers_render_as_dashed_edges() {
        let out = dot(r#"
            state_machine T {
                initial state A { on E -> A }
                global { on PowerLoss -> A }
            }
        "#);
        // The local E edge is solid, the global PowerLoss edge is dashed.
        assert!(out.contains("label=\"E\", style=solid"));
        assert!(out.contains("label=\"PowerLoss\", style=dashed"));
    }

    #[test]
    fn unhandled_target_creates_no_edge() {
        let out = dot(r#"
            state_machine T {
                initial state A { on E -> unhandled }
            }
        "#);
        // The state node exists, but there is no `-> ` edge into anything
        // other than the start pseudostate arrow.
        let arrow_count = out.matches(" -> ").count();
        assert_eq!(
            arrow_count, 1,
            "only the start pseudostate arrow should be present:\n{out}",
        );
    }

    #[test]
    fn undefined_target_renders_red_stub_node() {
        let out = dot(r#"
            state_machine T {
                initial state A { on E -> Nowhere }
            }
        "#);
        assert!(out.contains("label=\"?Nowhere\""));
        assert!(out.contains("color=\"#dc2626\""));
    }

    #[test]
    fn guard_expression_appears_in_edge_label() {
        let out = dot(r#"
            sensor x: bool
            sensor y: bool
            state_machine T {
                initial state A {
                    requires {
                        x: true
                        y: true
                    }
                    on E where x && y -> A
                }
            }
        "#);
        assert!(
            out.contains("label=\"E [x && y]\""),
            "guard expression must appear bracketed in the edge label:\n{out}",
        );
    }

    #[test]
    fn event_parameters_appear_in_edge_label() {
        let out = dot(r#"
            state_machine T {
                initial state A {
                    on Tick(d: duration_ms where d >= 100) -> A
                }
            }
        "#);
        assert!(
            out.contains("label=\"Tick(d)\""),
            "event parameters must appear parenthesised:\n{out}",
        );
    }

    #[test]
    fn two_machines_become_two_clusters() {
        let out = dot(r#"
            state_machine A { initial state X { on E -> X } }
            state_machine B { initial state Y { on F -> Y } }
        "#);
        assert!(out.contains("subgraph cluster_m0"));
        assert!(out.contains("subgraph cluster_m1"));
        assert!(out.contains("label = \"A\""));
        assert!(out.contains("label = \"B\""));
    }

    #[test]
    fn dot_escape_handles_quotes_and_backslashes() {
        // Construct an Ir that pretty-prints a string literal in a guard
        // — actuator string arguments are the obvious path. The guard
        // syntax above doesn't accept strings, so we test the helper
        // directly. dot_escape is the security-relevant edge: an
        // unescaped `"` would break the DOT document.
        assert_eq!(dot_escape(r#"hi"there"#), r#"hi\"there"#);
        assert_eq!(dot_escape("back\\slash"), "back\\\\slash");
        assert_eq!(dot_escape("line\nbreak"), "line\\nbreak");
    }

    #[test]
    fn output_is_deterministic() {
        let src = r#"
            state_machine T {
                initial state A { on E -> B }
                state         B { on F -> A }
                global { on Reset -> A }
            }
        "#;
        let a = dot(src);
        let b = dot(src);
        assert_eq!(a, b, "DOT output must be byte-identical between runs");
    }
}
