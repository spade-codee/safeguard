//! Intermediate representation for Safeguard state machines.
//!
//! The IR is a graph-shaped view of a parsed [`Program`]. Each state
//! machine becomes a `petgraph::DiGraph` with one node per state and one
//! edge per resolved transition. Transitions whose target is `unhandled`
//! or references a state that does not exist are still recorded on the
//! source state (with a [`TransitionTargetRef`] discriminant), but they
//! create no graph edge — they have no destination node.
//!
//! ## Why an IR at all
//!
//! 1. **Graph algorithms become one-liners.** SG009 (deadlock) is
//!    `petgraph::algo::tarjan_scc(&machine.graph)`. Reachability is a
//!    bounded `Dfs` from the initial node. Hand-written graph traversal
//!    is exactly the kind of code that reviewers at Tesla Autopilot
//!    push back on, and exactly the kind of code that is hard to audit
//!    for safety-critical use.
//! 2. **Backends share one stable shape.** The C99, TLA+ and DOT
//!    generators all consume `Ir`. None of them have to revisit the
//!    AST or the source string.
//! 3. **Globals are uniform.** Each handler in `global { ... }` is
//!    folded into every state's effective transition set, except where
//!    a local handler on the same event shadows it. The verifier and
//!    backends see one flat transition list per state, and the
//!    [`HandlerOrigin`] field on each transition records its
//!    provenance for diagnostics.
//!
//! The IR build is **infallible** by design: every program that parses
//! produces a valid [`Ir`]. Diagnostics like "undefined state
//! reference" (SG006) or "deadlock SCC" (SG009) are the verifier's job.
//! The IR carries enough information — including span-preserving
//! [`TransitionTargetRef::Undefined`] entries — for the verifier to
//! emit them with source-precise labels.
//!
//! # Example
//!
//! ```
//! use safeguard_parser::parse;
//! use safeguard_ir::Ir;
//!
//! let src = r#"
//!     state_machine Toggle {
//!         initial state Off { on Press -> On  }
//!         state         On  { on Press -> Off }
//!     }
//! "#;
//! let program = parse(src).expect("parses");
//! let ir      = Ir::from_program(&program);
//! let toggle  = &ir.machines[0];
//!
//! assert_eq!(toggle.events.len(),       1); // just "Press"
//! assert_eq!(toggle.state_index.len(),  2);
//! assert!  (toggle.initial.is_some());
//! ```

use std::collections::{BTreeMap, BTreeSet};

use petgraph::graph::{DiGraph, NodeIndex};
use safeguard_parser::{
    ast::{
        ActionStmt, ActuatorDecl, EventHandler, EventParam, Expr, Program, RequiresClause,
        SensorDecl, Spanned, State, StateMachine, TransitionTarget,
    },
    Span,
};

// ─── Public IR types ──────────────────────────────────────────────────

/// Top-level IR: every state machine in the program, plus the sensor
/// and actuator declarations carried through verbatim from the AST.
///
/// The verifier and code generators consume `Ir` directly; they never
/// re-parse and never look back at the original source.
#[derive(Debug, Clone)]
pub struct Ir {
    /// All sensor declarations, unchanged from the AST.
    pub sensors: Vec<SensorDecl>,
    /// All actuator declarations, unchanged from the AST.
    pub actuators: Vec<ActuatorDecl>,
    /// One [`Machine`] per `state_machine` in source order.
    pub machines: Vec<Machine>,
}

/// IR for a single state machine.
#[derive(Debug, Clone)]
pub struct Machine {
    /// Machine name (from `state_machine Name { ... }`).
    pub name: Spanned<String>,
    /// Span covering the whole `state_machine ... { ... }` block.
    pub span: Span,
    /// The state-transition graph. Edges exist only for transitions
    /// whose target is a resolved state inside this machine — entries
    /// with [`TransitionTargetRef::Unhandled`] or
    /// [`TransitionTargetRef::Undefined`] are recorded on the source
    /// [`StateNode`] but contribute no edge.
    pub graph: DiGraph<StateNode, EdgeInfo>,
    /// Map from state name to its [`NodeIndex`]. First declaration
    /// wins on duplicates — the verifier emits the duplicate-state
    /// diagnostic by rescanning the AST, so the IR does not need to
    /// model the collision.
    pub state_index: BTreeMap<String, NodeIndex>,
    /// The initial state, if exactly one `initial state` was declared.
    /// `None` if zero or several were marked initial; the verifier
    /// emits the appropriate diagnostic in either case.
    pub initial: Option<NodeIndex>,
    /// All distinct event names appearing in any handler (local or
    /// global) in this machine. Used by SG001 (completeness).
    pub events: BTreeSet<String>,
    /// The raw global handlers from this machine's `global { ... }`
    /// block, preserved verbatim. They are *also* folded into each
    /// state's `transitions` list with [`HandlerOrigin::Global`], so a
    /// verifier or code generator that wants the per-state effective
    /// view never needs to consult `globals` directly.
    pub globals: Vec<Transition>,
}

/// A state in the IR graph.
#[derive(Debug, Clone)]
pub struct StateNode {
    /// State name.
    pub name: Spanned<String>,
    /// True if this state was declared `initial state`.
    pub is_initial: bool,
    /// Span of the `initial` keyword, when present — preserved so the
    /// duplicate-initial-state diagnostic can label every offender.
    pub initial_kw_span: Option<Span>,
    /// `requires` clauses attached to this state, unchanged from AST.
    pub requires: Vec<RequiresClause>,
    /// `entry { ... }` actions, unchanged from AST.
    pub entry_actions: Vec<ActionStmt>,
    /// `exit { ... }` actions, unchanged from AST.
    pub exit_actions: Vec<ActionStmt>,
    /// Effective transitions out of this state: local handlers in
    /// source order, followed by any globals not shadowed by a local
    /// handler on the same event. Includes `unhandled` and
    /// undefined-target entries — the verifier needs the complete
    /// picture for SG001 / SG006.
    pub transitions: Vec<Transition>,
    /// Span of the whole `state ... { ... }` block.
    pub span: Span,
}

/// One outgoing transition from a state.
#[derive(Debug, Clone)]
pub struct Transition {
    /// Event name (the identifier after `on`).
    pub event: Spanned<String>,
    /// Event parameters with their per-parameter `where` guards.
    pub event_params: Vec<EventParam>,
    /// Optional top-level guard (`on E where guard -> T`).
    pub guard: Option<Expr>,
    /// Resolved transition target.
    pub target: TransitionTargetRef,
    /// Actions in the `{ ... }` block following the arrow.
    pub actions: Vec<ActionStmt>,
    /// Provenance: local handler vs inherited from the global block.
    pub origin: HandlerOrigin,
    /// Span of the whole handler in source.
    pub span: Span,
}

/// Resolved transition target. State names are resolved against the
/// containing machine. If the lookup fails, the original
/// [`Spanned<String>`] is preserved as
/// [`TransitionTargetRef::Undefined`] so the verifier can emit a
/// span-precise SG006 diagnostic.
#[derive(Debug, Clone)]
pub enum TransitionTargetRef {
    /// A state inside this machine.
    State(NodeIndex),
    /// The literal `unhandled` keyword (span of the keyword itself).
    Unhandled(Span),
    /// A target identifier that does not match any declared state in
    /// this machine. The original name is preserved for diagnostics.
    Undefined(Spanned<String>),
}

/// Origin of a transition handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerOrigin {
    /// A handler declared inside the state's own block.
    Local,
    /// A handler declared in the machine-wide `global { ... }` block
    /// and inherited by this state.
    Global,
}

/// Payload stored on every resolved-target edge in the machine's
/// graph. Carries just enough to attribute SCC / reachability findings
/// back to the source handler.
#[derive(Debug, Clone)]
pub struct EdgeInfo {
    /// Event that triggers this transition.
    pub event: Spanned<String>,
    /// Local or inherited-from-global.
    pub origin: HandlerOrigin,
    /// Span of the handler that created this edge.
    pub span: Span,
}

// ─── Construction ────────────────────────────────────────────────────

impl Ir {
    /// Build the IR from a parsed [`Program`].
    ///
    /// Infallible: a program that parses always produces a valid IR.
    /// Diagnostics about undefined state references, deadlocks,
    /// missing handlers, etc. are emitted later by the verifier
    /// (`safeguard-types`).
    pub fn from_program(program: &Program) -> Self {
        let machines = program.machines.iter().map(Machine::from_ast).collect();
        Self {
            sensors: program.sensors.clone(),
            actuators: program.actuators.clone(),
            machines,
        }
    }
}

impl Machine {
    /// Look up a state by name.
    pub fn state_by_name(&self, name: &str) -> Option<NodeIndex> {
        self.state_index.get(name).copied()
    }

    /// Borrow the [`StateNode`] at `ix`.
    pub fn state(&self, ix: NodeIndex) -> &StateNode {
        &self.graph[ix]
    }

    /// The shortest event sequence from the initial state to `target`.
    ///
    /// Each step is the event and the state it leads to. The path is empty
    /// when `target` is the initial state, and `None` when there is no
    /// initial state or `target` cannot be reached. Guards are not
    /// evaluated, so a step may also need particular sensor values.
    pub fn path_from_initial(&self, target: NodeIndex) -> Option<Vec<(&str, NodeIndex)>> {
        let start = self.initial?;
        let mut came_from: BTreeMap<NodeIndex, (NodeIndex, &str)> = BTreeMap::new();
        let mut queue = std::collections::VecDeque::from([start]);
        while let Some(state) = queue.pop_front() {
            if state == target {
                let mut path = Vec::new();
                let mut at = target;
                while at != start {
                    let (previous, event) = came_from.get(&at)?;
                    path.push((*event, at));
                    at = *previous;
                }
                path.reverse();
                return Some(path);
            }
            for t in &self.state(state).transitions {
                if let TransitionTargetRef::State(next) = t.target {
                    if next != start && !came_from.contains_key(&next) {
                        came_from.insert(next, (state, t.event.value.as_str()));
                        queue.push_back(next);
                    }
                }
            }
        }
        None
    }

    /// Build a single machine's IR.
    ///
    /// Algorithm:
    ///
    /// 1. **Allocate nodes.** Create one graph node per state with an
    ///    empty `transitions` list. Record name→NodeIndex (first
    ///    declaration wins on duplicates) and the initial state.
    /// 2. **Resolve globals.** Convert each handler in the `global`
    ///    block to a [`Transition`], sharing the name lookup table.
    /// 3. **Per-state effective transitions.** For each state, append
    ///    local handlers (in source order), then append any global
    ///    whose event is not already covered by a local handler.
    ///    Collect events into the machine-level set.
    /// 4. **Stage edges.** Walk each state's effective transitions and
    ///    queue an `EdgeInfo` edge for every resolved-state target.
    /// 5. **Commit edges.** Petgraph forbids holding a mutable node
    ///    borrow alongside `add_edge`, so edges are accumulated in a
    ///    side `Vec` and added in a final pass.
    fn from_ast(sm: &StateMachine) -> Self {
        let mut graph: DiGraph<StateNode, EdgeInfo> = DiGraph::new();
        let mut state_index: BTreeMap<String, NodeIndex> = BTreeMap::new();
        let mut initial: Option<NodeIndex> = None;
        let mut events: BTreeSet<String> = BTreeSet::new();
        let mut nodes: Vec<(NodeIndex, &State)> = Vec::with_capacity(sm.states.len());

        // Phase 1: allocate nodes.
        for state in &sm.states {
            let node = StateNode {
                name: state.name.clone(),
                is_initial: state.is_initial,
                initial_kw_span: state.initial_kw_span.clone(),
                requires: state.requires.clone(),
                entry_actions: state.entry_actions.clone(),
                exit_actions: state.exit_actions.clone(),
                transitions: Vec::new(),
                span: state.span.clone(),
            };
            let ix = graph.add_node(node);
            state_index.entry(state.name.value.clone()).or_insert(ix);
            if state.is_initial && initial.is_none() {
                initial = Some(ix);
            }
            nodes.push((ix, state));
        }

        // Phase 2: resolve globals once, then reuse for every state.
        let globals: Vec<Transition> = sm
            .globals
            .iter()
            .map(|h| transition_from_handler(h, &state_index, HandlerOrigin::Global))
            .collect();
        for g in &globals {
            events.insert(g.event.value.clone());
        }

        // Phase 3: build effective per-state transition lists and
        // stage graph edges.
        let mut edges_to_add: Vec<(NodeIndex, NodeIndex, EdgeInfo)> = Vec::new();
        for &(source_ix, state) in &nodes {
            let mut transitions: Vec<Transition> =
                Vec::with_capacity(state.handlers.len() + globals.len());

            let mut local_events: BTreeSet<String> = BTreeSet::new();
            for h in &state.handlers {
                let t = transition_from_handler(h, &state_index, HandlerOrigin::Local);
                local_events.insert(t.event.value.clone());
                events.insert(t.event.value.clone());
                transitions.push(t);
            }
            for g in &globals {
                if !local_events.contains(&g.event.value) {
                    transitions.push(g.clone());
                }
            }
            // Stage edges for resolved-target transitions only.
            for t in &transitions {
                if let TransitionTargetRef::State(target_ix) = t.target {
                    edges_to_add.push((
                        source_ix,
                        target_ix,
                        EdgeInfo {
                            event: t.event.clone(),
                            origin: t.origin,
                            span: t.span.clone(),
                        },
                    ));
                }
            }
            graph[source_ix].transitions = transitions;
        }

        // Phase 4: commit edges.
        for (s, d, info) in edges_to_add {
            graph.add_edge(s, d, info);
        }

        Self {
            name: sm.name.clone(),
            span: sm.span.clone(),
            graph,
            state_index,
            initial,
            events,
            globals,
        }
    }
}

/// Convert one [`EventHandler`] AST node into a [`Transition`], resolving
/// its target against the machine-local name table. Shared between local
/// handler conversion and global handler conversion.
fn transition_from_handler(
    h: &EventHandler,
    state_index: &BTreeMap<String, NodeIndex>,
    origin: HandlerOrigin,
) -> Transition {
    let target = match &h.target {
        TransitionTarget::State(name) => match state_index.get(&name.value) {
            Some(ix) => TransitionTargetRef::State(*ix),
            None => TransitionTargetRef::Undefined(name.clone()),
        },
        TransitionTarget::Unhandled(span) => TransitionTargetRef::Unhandled(span.clone()),
    };
    Transition {
        event: h.event.clone(),
        event_params: h.event_params.clone(),
        guard: h.guard.clone(),
        target,
        actions: h.actions.clone(),
        origin,
        span: h.span.clone(),
    }
}

// ─── Unit tests ───────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use petgraph::algo::tarjan_scc;
    use safeguard_parser::parse;

    /// Helper: parse + IR-build, panicking on any parse error.
    fn ir(src: &str) -> Ir {
        let program = parse(src).expect("test sources must parse");
        Ir::from_program(&program)
    }

    #[test]
    fn empty_program_has_no_machines() {
        let ir = ir("");
        assert!(ir.machines.is_empty());
    }

    #[test]
    fn single_machine_builds_one_node_per_state() {
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> B }
                state         B { on E -> A }
            }
        "#);
        let m = &ir.machines[0];
        assert_eq!(m.graph.node_count(), 2);
        assert_eq!(m.graph.edge_count(), 2);
        assert_eq!(m.events.len(), 1);
        assert!(m.events.contains("E"));
        assert_eq!(m.initial, m.state_by_name("A"));
    }

    #[test]
    fn unhandled_target_does_not_create_edge() {
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> unhandled }
            }
        "#);
        let m = &ir.machines[0];
        assert_eq!(m.graph.node_count(), 1);
        assert_eq!(m.graph.edge_count(), 0);
        let a = m.state_by_name("A").unwrap();
        let transitions = &m.state(a).transitions;
        assert_eq!(transitions.len(), 1);
        assert!(matches!(
            transitions[0].target,
            TransitionTargetRef::Unhandled(_)
        ));
    }

    #[test]
    fn undefined_target_is_preserved_with_span() {
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> Nonexistent }
            }
        "#);
        let m = &ir.machines[0];
        // No edge, but the transition itself is recorded.
        assert_eq!(m.graph.edge_count(), 0);
        let a = m.state_by_name("A").unwrap();
        let transitions = &m.state(a).transitions;
        assert_eq!(transitions.len(), 1);
        match &transitions[0].target {
            TransitionTargetRef::Undefined(name) => assert_eq!(name.value, "Nonexistent"),
            other => panic!("expected Undefined, got {other:?}"),
        }
    }

    #[test]
    fn globals_are_inherited_with_global_origin() {
        // PowerLoss is global, A has no local handler for it, so it
        // should appear in A's effective transitions with origin=Global.
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> A }
                global { on PowerLoss -> A }
            }
        "#);
        let m = &ir.machines[0];
        let a = m.state_by_name("A").unwrap();
        let transitions = &m.state(a).transitions;
        assert_eq!(transitions.len(), 2);
        assert_eq!(transitions[0].event.value, "E");
        assert_eq!(transitions[0].origin, HandlerOrigin::Local);
        assert_eq!(transitions[1].event.value, "PowerLoss");
        assert_eq!(transitions[1].origin, HandlerOrigin::Global);
        // The global handler must also add a real graph edge so SCC
        // analysis sees it.
        assert_eq!(m.graph.edge_count(), 2);
    }

    #[test]
    fn local_handler_shadows_global() {
        // Local `on E -> B` should suppress the inherited global
        // `on E -> A` for state A. State B has no local E handler, so
        // it inherits the global.
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> B }
                state         B { on F -> A }
                global { on E -> A }
            }
        "#);
        let m = &ir.machines[0];
        let a = m.state_by_name("A").unwrap();
        let b = m.state_by_name("B").unwrap();

        // A has only the local E handler.
        let a_transitions = &m.state(a).transitions;
        assert_eq!(a_transitions.len(), 1);
        assert_eq!(a_transitions[0].event.value, "E");
        assert_eq!(a_transitions[0].origin, HandlerOrigin::Local);

        // B has local F + inherited global E.
        let b_transitions = &m.state(b).transitions;
        assert_eq!(b_transitions.len(), 2);
        assert_eq!(b_transitions[0].event.value, "F");
        assert_eq!(b_transitions[0].origin, HandlerOrigin::Local);
        assert_eq!(b_transitions[1].event.value, "E");
        assert_eq!(b_transitions[1].origin, HandlerOrigin::Global);
    }

    #[test]
    fn tarjan_scc_finds_deadlock_pair() {
        // Two-state SCC with no escape — the verifier's SG009 will
        // call exactly this petgraph routine.
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> B }
                state         B { on E -> C }
                state         C { on E -> B }
            }
        "#);
        let m = &ir.machines[0];
        let sccs = tarjan_scc(&m.graph);
        // Tarjan returns one SCC per connected component, including
        // singletons. We expect three SCCs: {A}, and {B,C} together.
        // (Petgraph orders SCCs in reverse-topological order, but we
        // don't depend on that here.)
        let has_bc_scc = sccs.iter().any(|scc| {
            scc.len() == 2
                && scc.iter().any(|&ix| m.state(ix).name.value == "B")
                && scc.iter().any(|&ix| m.state(ix).name.value == "C")
        });
        assert!(has_bc_scc, "expected B/C to share an SCC, got {sccs:?}");
    }

    #[test]
    fn duplicate_state_keeps_first_in_index() {
        // Two states both named A — first wins in the lookup table,
        // both nodes exist in the graph (duplicate-state diagnostics
        // are the verifier's job).
        let ir = ir(r#"
            state_machine T {
                initial state A { on E -> A }
                state         A { on F -> A }
            }
        "#);
        let m = &ir.machines[0];
        assert_eq!(m.graph.node_count(), 2);
        assert_eq!(m.state_index.len(), 1);
    }

    #[test]
    fn sensors_and_actuators_pass_through() {
        let ir = ir(r#"
            sensor s: bool
            actuator a(x: bool)
            state_machine T { initial state X { on E -> X } }
        "#);
        assert_eq!(ir.sensors.len(), 1);
        assert_eq!(ir.actuators.len(), 1);
        assert_eq!(ir.sensors[0].name.value, "s");
        assert_eq!(ir.actuators[0].name.value, "a");
    }
}
