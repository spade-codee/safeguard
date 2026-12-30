//! C99 code generator for Safeguard.
//!
//! [`render`] takes an [`Ir`] and returns a [`CFiles`] pair — one header
//! and one source — that together compile under `cc -std=c99 -Wall
//! -Wextra -Werror` and run on bare metal. The generator holds to four
//! firmware-grade constraints, none of which are negotiable for the
//! kind of Cortex-M flight-software targets the Safeguard pitch
//! addresses:
//!
//! - **No heap.** No `malloc`, no `free`. All state lives in a
//!   caller-supplied `sg_<machine>_context_t`.
//! - **No global mutable state.** The dispatch function is reentrant by
//!   construction; multiple instances of the same machine coexist as
//!   long as the caller hands each its own context.
//! - **C99 only.** No C11 atomics, no compound literals, no C++
//!   keywords leak through. `//` comments are avoided in favour of
//!   `/* */` for maximum portability into legacy toolchains.
//! - **Every event has a defined disposition.** A transition either
//!   fires (target state set, actions called), is explicitly
//!   `unhandled` (return cleanly), or routes through the firmware-
//!   provided `safeguard_unhandled_event` hook. There is no path where
//!   an event silently drops on the floor.
//!
//! ## What the firmware provides
//!
//! The generated header declares (as `extern`) every interface symbol
//! the FSM needs but cannot synthesise itself:
//!
//! - One **sensor getter** per `sensor name: type` — `sg_sensor_<name>()`.
//! - One **actuator** per `actuator name(params)` — unprefixed, with the
//!   exact signature the firmware already exposes.
//! - The **fault hook** `safeguard_unhandled_event(machine, state, event)`.
//!
//! The firmware also has to `typedef` any sensor / actuator type that
//! is not `bool` or `string`. The Safeguard language treats those
//! identifiers as opaque tokens — `pressure_pa`, `duration_ms`, etc. —
//! and lets the firmware bind them to a concrete representation. The
//! generator emits a banner comment in the header reminding the
//! integrator of this contract.
//!
//! ## Event parameters
//!
//! A machine whose events carry parameters gets one more dispatch
//! argument, `const sg_<machine>_event_data_t *data`: a union with one
//! struct per event. `where` clauses on parameters are compiled into the
//! guard. Delivering such an event without its data (`NULL`) never fires
//! the transition; it goes to the fault hook. Machines without event
//! parameters keep the two-argument dispatch.
//!
//! ## Limitations
//!
//! - **`requires` clauses are not emitted as runtime checks.** They
//!   are static preconditions; the verifier (SG004) proves them at
//!   compile time. Firmware that wants belt-and-suspenders runtime
//!   checks can synthesise them from the static analyser's output.

use std::collections::BTreeMap;
use std::fmt::Write;

use petgraph::graph::NodeIndex;
use safeguard_ir::{HandlerOrigin, Ir, Machine, StateNode, Transition, TransitionTargetRef};
use safeguard_parser::ast::{ActionStmt, ActuatorDecl, BinaryOp, Expr, Lit, SensorDecl, UnaryOp};

/// The header / source pair emitted for one Safeguard program.
///
/// The CLI writes these to `<basename>.h` and `<basename>.c`; the
/// `#include` in the source uses the fixed name `safeguard_fsm.h`, so
/// the CLI emits the header under that name regardless of the input
/// file's basename. Embedded projects routinely keep all generated
/// headers in a single directory, so a stable name avoids surprises.
#[derive(Debug, Clone)]
pub struct CFiles {
    /// `.h` content. Idempotent include guard: `SAFEGUARD_FSM_H`.
    pub header: String,
    /// `.c` content. Includes only `"safeguard_fsm.h"`.
    pub source: String,
}

/// Render the entire program to a C99 header + source pair.
///
/// Like the DOT generator, this is total: any IR built by
/// `safeguard-ir` produces well-formed output. The verifier owns
/// quality control of the input; the generator does not double-check.
pub fn render(ir: &Ir) -> CFiles {
    let emitter = Emitter::new(ir);
    CFiles {
        header: emitter.emit_header(),
        source: emitter.emit_source(),
    }
}

// ─── Internals ────────────────────────────────────────────────────────

/// Lightweight per-call context. Memoises the sensor table so guard /
/// action rendering can ask "is this ident a sensor?" in O(log n).
struct Emitter<'a> {
    ir: &'a Ir,
    sensor_types: BTreeMap<&'a str, &'a str>,
}

/// Per-machine derived name bundle. Computed once at the top of
/// dispatch emission and threaded through the per-state / per-event
/// helpers. Keeps the helper signatures short and the clippy
/// `too_many_arguments` lint satisfied.
struct MachineCtx<'a> {
    m: &'a Machine,
    m_lc: String,
    m_uc: String,
    mname: &'a str,
}

impl<'a> MachineCtx<'a> {
    fn new(m: &'a Machine) -> Self {
        let m_lc = pascal_to_snake(&m.name.value);
        let m_uc = m_lc.to_ascii_uppercase();
        Self {
            m,
            m_lc,
            m_uc,
            mname: m.name.value.as_str(),
        }
    }
}

impl<'a> Emitter<'a> {
    fn new(ir: &'a Ir) -> Self {
        let sensor_types = ir
            .sensors
            .iter()
            .map(|s| (s.name.value.as_str(), s.ty.value.as_str()))
            .collect();
        Self { ir, sensor_types }
    }

    // ─── Header ───────────────────────────────────────────────────────

    fn emit_header(&self) -> String {
        let mut out = String::new();
        emit_file_banner(&mut out);
        let _ = writeln!(out, "#ifndef SAFEGUARD_FSM_H");
        let _ = writeln!(out, "#define SAFEGUARD_FSM_H");
        let _ = writeln!(out);
        let _ = writeln!(out, "#include <stdbool.h>");
        let _ = writeln!(out, "#include <stddef.h>");
        let _ = writeln!(out, "#include <stdint.h>");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "/* The firmware must provide this header before compilation,"
        );
        let _ = writeln!(
            out,
            " * declaring any user-defined sensor / actuator type used"
        );
        let _ = writeln!(out, " * below (e.g. typedef double speed_kph;).");
        let _ = writeln!(out, " */");
        let _ = writeln!(out, "#include \"safeguard_user_types.h\"");
        let _ = writeln!(out);
        let _ = writeln!(out, "#ifdef __cplusplus");
        let _ = writeln!(out, "extern \"C\" {{");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out);
        emit_typedef_contract(&mut out);
        emit_sensor_externs(&mut out, &self.ir.sensors);
        emit_actuator_externs(&mut out, &self.ir.actuators);
        emit_fault_hook(&mut out);
        for m in &self.ir.machines {
            emit_machine_header(&mut out, m);
        }
        let _ = writeln!(out, "#ifdef __cplusplus");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out);
        let _ = writeln!(out, "#endif /* SAFEGUARD_FSM_H */");
        out
    }

    // ─── Source ───────────────────────────────────────────────────────

    fn emit_source(&self) -> String {
        let mut out = String::new();
        emit_file_banner(&mut out);
        let _ = writeln!(out, "#include \"safeguard_fsm.h\"");
        let _ = writeln!(out);
        for m in &self.ir.machines {
            self.emit_machine_source(&mut out, m);
        }
        out
    }

    fn emit_machine_source(&self, out: &mut String, m: &Machine) {
        let mname = &m.name.value;
        let m_lc = pascal_to_snake(mname);
        let _ = writeln!(out, "/* ─── Machine: {mname} ─── */");
        let _ = writeln!(out);
        self.emit_event_name_helper(out, m, &m_lc);
        self.emit_init(out, m, &m_lc);
        self.emit_dispatch(out, m, &m_lc);
        let _ = writeln!(out);
    }

    fn emit_event_name_helper(&self, out: &mut String, m: &Machine, m_lc: &str) {
        let m_uc = m_lc.to_ascii_uppercase();
        let _ = writeln!(
            out,
            "static const char *sg_{m_lc}_event_name(sg_{m_lc}_event_t event) {{",
        );
        if m.events.is_empty() {
            let _ = writeln!(out, "    (void)event;");
            let _ = writeln!(out, "    return \"\";");
        } else {
            let _ = writeln!(out, "    switch (event) {{");
            for ev in &m.events {
                let ev_uc = pascal_to_screaming_snake(ev);
                let _ = writeln!(
                    out,
                    "        case SG_{m_uc}_EVENT_{ev_uc}: return \"{ev}\";",
                );
            }
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "    return \"?\";");
        }
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    fn emit_init(&self, out: &mut String, m: &Machine, m_lc: &str) {
        let m_uc = m_lc.to_ascii_uppercase();
        let _ = writeln!(out, "void sg_{m_lc}_init(sg_{m_lc}_context_t *ctx) {{");
        match m.initial {
            None => {
                // No initial state. SG006 was raised; emit a no-op so
                // the binary still links if the verifier is bypassed.
                let _ = writeln!(out, "    (void)ctx;");
                let _ = writeln!(
                    out,
                    "    /* No initial state declared (Safeguard SG006). */"
                );
            }
            Some(init_ix) => {
                let s = m.state(init_ix);
                let state_uc = pascal_to_screaming_snake(&s.name.value);
                let _ = writeln!(out, "    ctx->state = SG_{m_uc}_STATE_{state_uc};");
                if !s.entry_actions.is_empty() {
                    let _ = writeln!(out, "    /* Entry actions of initial state */");
                    self.emit_actions(out, &s.entry_actions, &Params::new(), "    ");
                }
            }
        }
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    fn emit_dispatch(&self, out: &mut String, m: &Machine, m_lc: &str) {
        let ctx = MachineCtx::new(m);
        let data = data_param(m, m_lc);
        let _ = writeln!(
            out,
            "void sg_{m_lc}_dispatch(sg_{m_lc}_context_t *ctx, sg_{m_lc}_event_t event{data}) {{",
        );
        if m.graph.node_count() == 0 {
            let _ = writeln!(out, "    (void)ctx; (void)event;");
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            return;
        }
        let _ = writeln!(out, "    switch (ctx->state) {{");
        for nx in m.graph.node_indices() {
            self.emit_state_case(out, &ctx, nx);
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    fn emit_state_case(&self, out: &mut String, ctx: &MachineCtx<'_>, nx: NodeIndex) {
        let MachineCtx {
            m,
            m_lc,
            m_uc,
            mname,
        } = ctx;
        let s = m.state(nx);
        let sname = &s.name.value;
        let state_uc = pascal_to_screaming_snake(sname);
        let _ = writeln!(out, "        case SG_{m_uc}_STATE_{state_uc}: {{");

        // Group transitions by event. Order within a group preserves
        // source order so a programmer reading the .c reads the same
        // dispatch chain they wrote in the .sg.
        let mut by_event: BTreeMap<&str, Vec<&Transition>> = BTreeMap::new();
        let mut event_order: Vec<&str> = Vec::new();
        for t in &s.transitions {
            let ev = t.event.value.as_str();
            if !by_event.contains_key(ev) {
                event_order.push(ev);
            }
            by_event.entry(ev).or_default().push(t);
        }

        if event_order.is_empty() {
            let _ = writeln!(out, "            (void)event;");
            let _ = writeln!(
                out,
                "            safeguard_unhandled_event(\"{mname}\", \"{sname}\", sg_{m_lc}_event_name(event));",
            );
            let _ = writeln!(out, "            return;");
            let _ = writeln!(out, "        }}");
            return;
        }

        let _ = writeln!(out, "            switch (event) {{");
        for ev in &event_order {
            let ev_uc = pascal_to_screaming_snake(ev);
            let _ = writeln!(out, "                case SG_{m_uc}_EVENT_{ev_uc}: {{");
            let group = &by_event[ev];
            self.emit_event_group(out, ctx, s, group);
            let _ = writeln!(out, "                }}");
        }
        let _ = writeln!(out, "                default:");
        let _ = writeln!(
            out,
            "                    safeguard_unhandled_event(\"{mname}\", \"{sname}\", sg_{m_lc}_event_name(event));",
        );
        let _ = writeln!(out, "                    return;");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
    }

    /// Emit the body of `case SG_<M>_EVENT_<E>: { ... }` — possibly
    /// multiple chained `if` blocks if the user wrote several handlers
    /// for the same event with different guards.
    fn emit_event_group(
        &self,
        out: &mut String,
        ctx: &MachineCtx<'_>,
        source: &StateNode,
        group: &[&Transition],
    ) {
        let MachineCtx { m_lc, mname, .. } = ctx;
        let sname = source.name.value.as_str();
        let indent = "                    ";
        let conditions: Vec<Option<String>> = group.iter().map(|t| self.condition(t)).collect();
        // Single unguarded handler is the common path; emit it
        // unconditionally, no `if (true)` cruft.
        if group.len() == 1 && conditions[0].is_none() {
            self.emit_transition_body(out, ctx, source, group[0], indent);
            let _ = writeln!(out, "{indent}return;");
            return;
        }
        let mut keyword = "if";
        for (t, condition) in group.iter().zip(&conditions) {
            let condition = condition.as_deref().unwrap_or("true");
            let _ = writeln!(out, "{indent}{keyword} ({condition}) {{");
            keyword = "else if";
            let inner = "                        ";
            self.emit_transition_body(out, ctx, source, t, inner);
            let _ = writeln!(out, "{inner}return;");
            let _ = writeln!(out, "{indent}}}");
        }
        // If every variant was guarded, falling out of the chain means
        // none matched; route through the fault hook.
        if conditions.iter().all(Option::is_some) {
            let _ = writeln!(out, "{indent}safeguard_unhandled_event(\"{mname}\", \"{sname}\", sg_{m_lc}_event_name(event));");
            let _ = writeln!(out, "{indent}return;");
        }
    }

    /// The C condition for a transition, or `None` if it always fires:
    /// its data is present, every parameter's `where` holds, and so does
    /// the handler's own guard.
    fn condition(&self, t: &Transition) -> Option<String> {
        let params = param_exprs(t);
        let mut parts = Vec::new();
        if !t.event_params.is_empty() {
            parts.push("data != NULL".to_string());
        }
        let guards = t.event_params.iter().filter_map(|p| p.guard.as_ref());
        parts.extend(guards.chain(&t.guard).map(|g| self.render_expr(g, &params)));
        (!parts.is_empty()).then(|| parts.join(" && "))
    }

    /// Emit the body of a single transition: exit actions, transition
    /// actions, state assignment, entry actions. Order matches UML
    /// semantics for an external transition (exit, action, entry).
    /// `unhandled` and `Undefined` targets short-circuit.
    fn emit_transition_body(
        &self,
        out: &mut String,
        ctx: &MachineCtx<'_>,
        source: &StateNode,
        t: &Transition,
        indent: &str,
    ) {
        let MachineCtx { m, m_uc, mname, .. } = ctx;
        if matches!(t.origin, HandlerOrigin::Global) {
            let _ = writeln!(out, "{indent}/* inherited from global block */");
        }

        match &t.target {
            TransitionTargetRef::State(target_ix) => {
                let target_state = &m.state(*target_ix).name.value;
                let target_uc = pascal_to_screaming_snake(target_state);
                // Exit actions of the source state — even for a
                // self-transition (UML "external transition" semantics).
                if !source.exit_actions.is_empty() {
                    self.emit_actions(out, &source.exit_actions, &Params::new(), indent);
                }
                if !t.actions.is_empty() {
                    self.emit_actions(out, &t.actions, &param_exprs(t), indent);
                }
                let _ = writeln!(out, "{indent}ctx->state = SG_{m_uc}_STATE_{target_uc};");
                // Entry actions of the target state.
                let entry = &m.state(*target_ix).entry_actions;
                if !entry.is_empty() {
                    self.emit_actions(out, entry, &Params::new(), indent);
                }
            }
            TransitionTargetRef::Unhandled(_) => {
                let _ = writeln!(out, "{indent}/* explicitly unhandled */");
            }
            TransitionTargetRef::Undefined(name) => {
                // Verifier flagged SG003. We cannot reference a state
                // that doesn't exist, so route through the fault hook.
                let _ = writeln!(
                    out,
                    "{indent}/* undefined target: '{}' — Safeguard SG003 */",
                    name.value,
                );
                let _ = writeln!(
                    out,
                    "{indent}safeguard_unhandled_event(\"{mname}\", \"{}\", \"{}\");",
                    source.name.value, t.event.value,
                );
            }
        }
    }

    fn emit_actions(
        &self,
        out: &mut String,
        actions: &[ActionStmt],
        params: &Params<'_>,
        indent: &str,
    ) {
        for a in actions {
            let args: Vec<String> = a.args.iter().map(|e| self.render_expr(e, params)).collect();
            let _ = writeln!(out, "{indent}{}({});", a.actuator.value, args.join(", "));
        }
    }

    // ─── Expression rendering ─────────────────────────────────────────

    /// Render a guard or action argument. `params` holds the event
    /// parameters in scope, which take precedence over sensors. A name that
    /// is neither was already rejected by SG010.
    fn render_expr(&self, e: &Expr, params: &Params<'_>) -> String {
        match e {
            Expr::Lit(lit) => match &lit.value {
                Lit::Bool(b) => b.to_string(),
                Lit::Int(i) => i.to_string(),
                Lit::Float(f) => format!("{f:?}"),
                Lit::Str(s) => format!("\"{}\"", c_string_escape(s)),
            },
            Expr::Ident(name) => {
                let n = name.value.as_str();
                if let Some(expr) = params.get(n) {
                    expr.clone()
                } else if self.sensor_types.contains_key(n) {
                    format!("sg_sensor_{n}()")
                } else {
                    n.to_string()
                }
            }
            Expr::Unary {
                op: UnaryOp::Not,
                expr,
                ..
            } => format!("!({})", self.render_expr(expr, params)),
            Expr::Binary { op, lhs, rhs, .. } => {
                let l = self.render_expr(lhs, params);
                let r = self.render_expr(rhs, params);
                let sym = match op {
                    BinaryOp::And => "&&",
                    BinaryOp::Or => "||",
                    BinaryOp::Eq => "==",
                    BinaryOp::Neq => "!=",
                    BinaryOp::Lt => "<",
                    BinaryOp::Le => "<=",
                    BinaryOp::Gt => ">",
                    BinaryOp::Ge => ">=",
                };
                format!("({l} {sym} {r})")
            }
        }
    }
}

/// Event parameters in scope, by name, with the C expression that reads each.
type Params<'a> = BTreeMap<&'a str, String>;

fn param_exprs(t: &Transition) -> Params<'_> {
    let event = pascal_to_snake(&t.event.value);
    t.event_params
        .iter()
        .map(|p| {
            let name = p.name.value.as_str();
            (name, format!("data->{event}.{name}"))
        })
        .collect()
}

/// Every event that carries parameters, with one handler that names them.
/// SG013 guarantees all handlers agree.
fn events_with_params(m: &Machine) -> BTreeMap<&str, &Transition> {
    let mut events = BTreeMap::new();
    for nx in m.graph.node_indices() {
        for t in &m.state(nx).transitions {
            if !t.event_params.is_empty() {
                events.entry(t.event.value.as_str()).or_insert(t);
            }
        }
    }
    events
}

/// The extra dispatch parameter, for machines that need one.
fn data_param(m: &Machine, m_lc: &str) -> String {
    if events_with_params(m).is_empty() {
        String::new()
    } else {
        format!(", const sg_{m_lc}_event_data_t *data")
    }
}

// ─── Header sub-emitters (no Emitter state needed) ────────────────────

fn emit_file_banner(out: &mut String) {
    let _ = writeln!(out, "/* SAFEGUARD-GENERATED — DO NOT EDIT.");
    let _ = writeln!(
        out,
        " * Edit the .sg source, then re-run `safeguard compile`."
    );
    let _ = writeln!(out, " */");
    let _ = writeln!(out);
}

fn emit_typedef_contract(out: &mut String) {
    let _ = writeln!(out, "/* Built-in type mappings: `bool` → C99 `bool`,");
    let _ = writeln!(
        out,
        " * `string` → `const char *`. Anything else passes through"
    );
    let _ = writeln!(
        out,
        " * verbatim and must be declared in safeguard_user_types.h. */"
    );
    let _ = writeln!(out);
}

fn emit_sensor_externs(out: &mut String, sensors: &[SensorDecl]) {
    if sensors.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "/* ─── Sensor getters (firmware-provided) ───────────────── */"
    );
    for s in sensors {
        let ty = c_type(&s.ty.value);
        let name = &s.name.value;
        let _ = writeln!(out, "extern {ty} sg_sensor_{name}(void);");
    }
    let _ = writeln!(out);
}

fn emit_actuator_externs(out: &mut String, actuators: &[ActuatorDecl]) {
    if actuators.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "/* ─── Actuators (firmware-provided) ────────────────────── */"
    );
    for a in actuators {
        let mut line = format!("extern void {}(", a.name.value);
        if a.params.is_empty() {
            line.push_str("void");
        } else {
            for (i, p) in a.params.iter().enumerate() {
                if i > 0 {
                    line.push_str(", ");
                }
                line.push_str(&format!("{} {}", c_type(&p.ty.value), p.name.value));
            }
        }
        line.push_str(");");
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);
}

fn emit_fault_hook(out: &mut String) {
    let _ = writeln!(
        out,
        "/* ─── Fault hook (firmware-provided) ───────────────────── */"
    );
    let _ = writeln!(
        out,
        "/* Called when an event arrives in a state that does not"
    );
    let _ = writeln!(
        out,
        " * handle it. Strings are static literals owned by the"
    );
    let _ = writeln!(
        out,
        " * generated source; the firmware may log, latch, reset, or"
    );
    let _ = writeln!(out, " * route to a safe mode as appropriate.");
    let _ = writeln!(out, " */");
    let _ = writeln!(out, "extern void safeguard_unhandled_event(");
    let _ = writeln!(out, "    const char *machine,");
    let _ = writeln!(out, "    const char *state,");
    let _ = writeln!(out, "    const char *event);");
    let _ = writeln!(out);
}

fn emit_machine_header(out: &mut String, m: &Machine) {
    let mname = &m.name.value;
    let m_lc = pascal_to_snake(mname);
    let m_uc = m_lc.to_ascii_uppercase();
    let _ = writeln!(
        out,
        "/* ─── Machine: {mname} ─────────────────────────────────── */"
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "typedef enum {{");
    for nx in m.graph.node_indices() {
        let s = &m.graph[nx];
        let state_uc = pascal_to_screaming_snake(&s.name.value);
        let comment = if s.is_initial { "  /* initial */" } else { "" };
        let _ = writeln!(out, "    SG_{m_uc}_STATE_{state_uc},{comment}");
    }
    let _ = writeln!(out, "}} sg_{m_lc}_state_t;");
    let _ = writeln!(out);

    let _ = writeln!(out, "typedef enum {{");
    for ev in &m.events {
        let ev_uc = pascal_to_screaming_snake(ev);
        let _ = writeln!(out, "    SG_{m_uc}_EVENT_{ev_uc},");
    }
    if m.events.is_empty() {
        // C forbids empty enums. Synthesise a sentinel.
        let _ = writeln!(
            out,
            "    SG_{m_uc}_EVENT__NONE  /* machine declares no events */"
        );
    }
    let _ = writeln!(out, "}} sg_{m_lc}_event_t;");
    let _ = writeln!(out);

    let _ = writeln!(out, "typedef struct {{");
    let _ = writeln!(out, "    sg_{m_lc}_state_t state;");
    let _ = writeln!(out, "}} sg_{m_lc}_context_t;");
    let _ = writeln!(out);

    let with_params = events_with_params(m);
    if !with_params.is_empty() {
        let _ = writeln!(
            out,
            "/* Event data. Fill in the member named after the event. */"
        );
        let _ = writeln!(out, "typedef union {{");
        for (event, t) in &with_params {
            let _ = writeln!(out, "    struct {{");
            for p in &t.event_params {
                let _ = writeln!(out, "        {} {};", c_type(&p.ty.value), p.name.value);
            }
            let _ = writeln!(out, "    }} {};", pascal_to_snake(event));
        }
        let _ = writeln!(out, "}} sg_{m_lc}_event_data_t;");
        let _ = writeln!(out);
    }
    let data = data_param(m, &m_lc);
    let _ = writeln!(out, "void sg_{m_lc}_init(sg_{m_lc}_context_t *ctx);");
    let _ = writeln!(
        out,
        "void sg_{m_lc}_dispatch(sg_{m_lc}_context_t *ctx, sg_{m_lc}_event_t event{data});"
    );
    let _ = writeln!(out);
}

// ─── String helpers ───────────────────────────────────────────────────

/// Map a Safeguard type identifier to its C99 equivalent. Anything not
/// in the built-in table passes through verbatim — the firmware
/// typedefs it.
fn c_type(ty: &str) -> String {
    match ty {
        "bool" => "bool".to_string(),
        "string" => "const char *".to_string(),
        other => other.to_string(),
    }
}

/// `LaneChange` → `lane_change`. Idempotent on already-snake_case
/// names: `fire_escape_motor` → `fire_escape_motor`.
fn pascal_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev_was_lower = false;
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            if prev_was_lower {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_was_lower = false;
        } else {
            out.push(c);
            prev_was_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        }
    }
    out
}

/// `LaneChange` → `LANE_CHANGE`.
fn pascal_to_screaming_snake(s: &str) -> String {
    pascal_to_snake(s).to_ascii_uppercase()
}

/// Escape a string for embedding inside a `"..."` C literal.
fn c_string_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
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

    fn gen(src: &str) -> CFiles {
        let program = parse(src).expect("test source must parse");
        let ir = Ir::from_program(&program);
        render(&ir)
    }

    #[test]
    fn header_has_include_guard_and_extern_c() {
        let f = gen("state_machine T { initial state A { on E -> A } }");
        assert!(f.header.contains("#ifndef SAFEGUARD_FSM_H"));
        assert!(f.header.contains("#define SAFEGUARD_FSM_H"));
        assert!(f.header.contains("#endif /* SAFEGUARD_FSM_H */"));
        assert!(f.header.contains("#ifdef __cplusplus"));
        assert!(f.header.contains("extern \"C\" {"));
    }

    #[test]
    fn header_includes_stdbool_and_stdint() {
        let f = gen("state_machine T { initial state A { on E -> A } }");
        assert!(f.header.contains("#include <stdbool.h>"));
        assert!(f.header.contains("#include <stdint.h>"));
    }

    #[test]
    fn source_includes_only_the_header() {
        let f = gen("state_machine T { initial state A { on E -> A } }");
        assert!(f.source.contains("#include \"safeguard_fsm.h\""));
        // No accidental stdlib include in the source.
        assert!(!f.source.contains("#include <stdio.h>"));
        assert!(!f.source.contains("#include <stdlib.h>"));
    }

    #[test]
    fn state_enum_is_emitted_with_initial_marker() {
        let f = gen(r#"
            state_machine TrafficLight {
                initial state Red    { on Timer -> Green  }
                state         Green  { on Timer -> Yellow }
                state         Yellow { on Timer -> Red    }
            }
        "#);
        assert!(f.header.contains("typedef enum {"));
        assert!(f
            .header
            .contains("SG_TRAFFIC_LIGHT_STATE_RED,  /* initial */"));
        assert!(f.header.contains("SG_TRAFFIC_LIGHT_STATE_GREEN,"));
        assert!(f.header.contains("SG_TRAFFIC_LIGHT_STATE_YELLOW,"));
        assert!(f.header.contains("} sg_traffic_light_state_t;"));
    }

    #[test]
    fn event_enum_collects_machine_wide_events() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E1 -> B }
                state         B { on E2 -> A }
            }
        "#);
        assert!(f.header.contains("SG_M_EVENT_E1"));
        assert!(f.header.contains("SG_M_EVENT_E2"));
    }

    #[test]
    fn dispatch_emits_outer_switch_on_state() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> B }
                state         B { on E -> A }
            }
        "#);
        assert!(f
            .source
            .contains("void sg_m_dispatch(sg_m_context_t *ctx, sg_m_event_t event)"));
        assert!(f.source.contains("switch (ctx->state)"));
        assert!(f.source.contains("case SG_M_STATE_A:"));
        assert!(f.source.contains("case SG_M_STATE_B:"));
    }

    #[test]
    fn init_sets_initial_state() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> A }
                state         B { on E -> A }
            }
        "#);
        assert!(f.source.contains("void sg_m_init(sg_m_context_t *ctx)"));
        assert!(f.source.contains("ctx->state = SG_M_STATE_A;"));
    }

    #[test]
    fn missing_initial_emits_safe_init_stub() {
        let f = gen(r#"
            state_machine M {
                state A { on E -> B }
                state B { on E -> A }
            }
        "#);
        assert!(f.source.contains("void sg_m_init(sg_m_context_t *ctx)"));
        assert!(f.source.contains("(void)ctx;"));
        assert!(f.source.contains("Safeguard SG006"));
    }

    #[test]
    fn unhandled_target_does_not_assign_state() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> unhandled }
            }
        "#);
        assert!(f.source.contains("/* explicitly unhandled */"));
        // The case for E should not assign state.
        let case_a = f
            .source
            .split("case SG_M_STATE_A:")
            .nth(1)
            .expect("must contain state A case");
        let until_end = case_a.split("case SG_M_STATE_").next().unwrap();
        assert!(!until_end.contains("ctx->state ="));
    }

    #[test]
    fn undefined_target_routes_to_fault_hook() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> Nowhere }
            }
        "#);
        assert!(f.source.contains("Safeguard SG003"));
        assert!(f.source.contains("safeguard_unhandled_event"));
    }

    #[test]
    fn states_with_no_handlers_emit_fault_hook() {
        // State B has no handlers at all (no globals to fold in).
        // Any event delivered while in B must route to the hook.
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> B }
                state         B { }
            }
        "#);
        let case_b = f
            .source
            .split("case SG_M_STATE_B:")
            .nth(1)
            .expect("must contain state B case");
        assert!(case_b.contains("safeguard_unhandled_event(\"M\", \"B\""));
    }

    #[test]
    fn sensor_extern_uses_user_type() {
        let f = gen(r#"
            sensor speed: speed_kph
            state_machine M { initial state A { on E -> A } }
        "#);
        assert!(f.header.contains("extern speed_kph sg_sensor_speed(void);"));
    }

    #[test]
    fn sensor_bool_maps_to_c_bool() {
        let f = gen(r#"
            sensor present: bool
            state_machine M { initial state A { on E -> A } }
        "#);
        assert!(f.header.contains("extern bool sg_sensor_present(void);"));
    }

    #[test]
    fn actuator_with_string_param_maps_to_const_char_ptr() {
        let f = gen(r#"
            actuator notify(msg: string)
            state_machine M { initial state A { on E -> A } }
        "#);
        assert!(f.header.contains("extern void notify(const char * msg);"));
    }

    #[test]
    fn actuator_void_takes_void_in_c() {
        let f = gen(r#"
            actuator engage()
            state_machine M { initial state A { on E -> A } }
        "#);
        assert!(f.header.contains("extern void engage(void);"));
    }

    #[test]
    fn entry_actions_run_on_initial_state_in_init() {
        let f = gen(r#"
            actuator engage()
            state_machine M {
                initial state A {
                    entry { do engage() }
                    on E -> A
                }
            }
        "#);
        // Init must call engage() after setting state.
        let init_body = f
            .source
            .split("void sg_m_init(sg_m_context_t *ctx) {")
            .nth(1)
            .expect("must contain init")
            .split("}\n")
            .next()
            .unwrap();
        assert!(init_body.contains("engage();"));
    }

    #[test]
    fn exit_then_entry_actions_run_on_external_transition() {
        let f = gen(r#"
            actuator on_exit_a()
            actuator on_action()
            actuator on_entry_b()
            state_machine M {
                initial state A {
                    exit  { do on_exit_a() }
                    on E -> B { do on_action() }
                }
                state B {
                    entry { do on_entry_b() }
                    on E -> A
                }
            }
        "#);
        // The transition body in case A → E must call exit then action
        // then set state then entry. Search for the order.
        let case_a = f
            .source
            .split("case SG_M_STATE_A:")
            .nth(1)
            .expect("state A case must exist")
            .split("case SG_M_STATE_B:")
            .next()
            .unwrap();
        let exit_pos = case_a
            .find("on_exit_a();")
            .expect("exit action must appear");
        let act_pos = case_a
            .find("on_action();")
            .expect("transition action must appear");
        let set_pos = case_a
            .find("ctx->state = SG_M_STATE_B;")
            .expect("state assignment must appear");
        let entry_pos = case_a
            .find("on_entry_b();")
            .expect("entry action must appear");
        assert!(exit_pos < act_pos);
        assert!(act_pos < set_pos);
        assert!(set_pos < entry_pos);
    }

    #[test]
    fn sensor_guard_compiles_to_getter_calls() {
        let f = gen(r#"
            sensor a: bool
            sensor b: bool
            state_machine M {
                initial state X {
                    requires {
                        a: true
                        b: true
                    }
                    on E where a && b -> X
                }
            }
        "#);
        // The guarded transition must check the sensor getters.
        assert!(f.source.contains("if ((sg_sensor_a() && sg_sensor_b()))"));
    }

    #[test]
    fn global_handler_inherits_with_comment() {
        let f = gen(r#"
            state_machine M {
                initial state A { on E -> A }
                global { on PowerLoss -> A }
            }
        "#);
        // The dispatch for state A must handle PowerLoss with a comment
        // marking it as inherited.
        let case_a = f
            .source
            .split("case SG_M_STATE_A:")
            .nth(1)
            .expect("state A case must exist");
        assert!(case_a.contains("case SG_M_EVENT_POWER_LOSS"));
        assert!(case_a.contains("inherited from global block"));
    }

    #[test]
    fn fault_hook_signature_is_three_const_char_ptrs() {
        let f = gen("");
        assert!(f.header.contains("extern void safeguard_unhandled_event("));
        assert!(f.header.contains("const char *machine,"));
        assert!(f.header.contains("const char *state,"));
        assert!(f.header.contains("const char *event);"));
    }

    #[test]
    fn pascal_to_snake_is_idempotent_on_snake_case() {
        assert_eq!(pascal_to_snake("fire_escape_motor"), "fire_escape_motor");
        assert_eq!(pascal_to_snake("LaneChange"), "lane_change");
        assert_eq!(pascal_to_snake("RocketAbort"), "rocket_abort");
        assert_eq!(pascal_to_snake("M"), "m");
    }

    #[test]
    fn c_string_escape_handles_quotes_backslashes_newlines() {
        assert_eq!(c_string_escape(r#"hi"there"#), r#"hi\"there"#);
        assert_eq!(c_string_escape("a\\b"), "a\\\\b");
        assert_eq!(c_string_escape("line\nbreak"), "line\\nbreak");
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
        let a = gen(src);
        let b = gen(src);
        assert_eq!(a.header, b.header);
        assert_eq!(a.source, b.source);
    }
}
