//! Abstract syntax tree for Safeguard.
//!
//! Design rules:
//!
//! 1. **Every node carries a span.** Diagnostics in Step 5 need to point
//!    at the exact source location, so span tracking starts in the AST
//!    and is preserved end-to-end.
//! 2. **The AST is shallow in semantics.** A `Spanned<String>` is used
//!    everywhere an identifier appears, even where it's "obviously" a
//!    type name. Type interpretation is the verifier's job — the parser
//!    is purely syntactic. This means `sensor x: int` and `sensor x: foo`
//!    parse identically; the verifier later rejects `foo` as not-a-type.
//! 3. **No `Box<dyn Trait>`.** Concrete variants throughout. Enum dispatch
//!    is faster, smaller, and far easier to audit than trait objects.

use safeguard_lexer::Span;

/// Generic value-with-span wrapper.
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned<T> {
    /// The wrapped value.
    pub value: T,
    /// Byte-range span in the original source.
    pub span: Span,
}

impl<T> Spanned<T> {
    /// Construct a `Spanned<T>` from a value and its span.
    pub fn new(value: T, span: Span) -> Self {
        Self { value, span }
    }
}

/// Top-level program: declarations and state machines, in any order in
/// the source, but bucketed here for easy downstream lookup.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Program {
    /// All `sensor` declarations.
    pub sensors:   Vec<SensorDecl>,
    /// All `actuator` declarations.
    pub actuators: Vec<ActuatorDecl>,
    /// All `state_machine` definitions.
    pub machines:  Vec<StateMachine>,
}

/// A `sensor name: type` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorDecl {
    /// Sensor name (the identifier after `sensor`).
    pub name: Spanned<String>,
    /// Type name (the identifier after the colon).
    pub ty:   Spanned<String>,
    /// Span covering the whole declaration.
    pub span: Span,
}

/// An `actuator name(params...)` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct ActuatorDecl {
    /// Actuator name.
    pub name:   Spanned<String>,
    /// Parameter list (may be empty for `actuator foo()`).
    pub params: Vec<Param>,
    /// Span covering the whole declaration.
    pub span:   Span,
}

/// A `name: type` parameter pair.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// Parameter name.
    pub name: Spanned<String>,
    /// Type name.
    pub ty:   Spanned<String>,
    /// Span covering the parameter.
    pub span: Span,
}

/// A complete `state_machine Name { ... }` block.
#[derive(Debug, Clone, PartialEq)]
pub struct StateMachine {
    /// State-machine name.
    pub name:    Spanned<String>,
    /// All states defined inside the machine.
    pub states:  Vec<State>,
    /// Event handlers from the optional `global { ... }` block. Every
    /// state is implicitly augmented with these by the verifier.
    pub globals: Vec<EventHandler>,
    /// Span of the whole `state_machine ... { ... }`.
    pub span:    Span,
}

/// A `state Name { ... }` (optionally `initial state Name { ... }`).
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// State name.
    pub name:               Spanned<String>,
    /// True iff this state was declared `initial state`.
    pub is_initial:         bool,
    /// Span of the `initial` keyword, when present — used by SG007 to
    /// point at *both* duplicate `initial` markers in its diagnostic.
    pub initial_kw_span:    Option<Span>,
    /// `requires` clauses (zero or one block, flattened to its clauses).
    pub requires:           Vec<RequiresClause>,
    /// Local event handlers declared inside this state.
    pub handlers:           Vec<EventHandler>,
    /// Actions in the optional `entry { ... }` block.
    pub entry_actions:      Vec<ActionStmt>,
    /// Actions in the optional `exit  { ... }` block.
    pub exit_actions:       Vec<ActionStmt>,
    /// Span of the whole `state ... { ... }`.
    pub span:               Span,
}

/// A single clause inside a `requires { ... }` block.
#[derive(Debug, Clone, PartialEq)]
pub struct RequiresClause {
    /// Sensor name (left of the colon).
    pub sensor:     Spanned<String>,
    /// The constraint (either a numeric range or a boolean equality).
    pub constraint: RequiresConstraint,
    /// Span of the whole clause.
    pub span:       Span,
}

/// A sensor constraint inside a `requires` clause.
#[derive(Debug, Clone, PartialEq)]
pub enum RequiresConstraint {
    /// Numeric range `lo..hi type_name`.
    Range {
        /// Lower bound (inclusive).
        lo:        Spanned<NumLit>,
        /// Upper bound (inclusive).
        hi:        Spanned<NumLit>,
        /// The type name the range is asserted against (e.g. `speed_kph`).
        type_name: Spanned<String>,
    },
    /// Boolean equality `true` or `false`.
    Bool(Spanned<bool>),
}

/// Numeric literal — integer or float — preserved as written.
#[derive(Debug, Clone, PartialEq)]
pub enum NumLit {
    /// Integer literal (e.g. `42`).
    Int(i64),
    /// Float literal (e.g. `0.0`).
    Float(f64),
}

/// One `on Event ... -> Target { ... }` handler.
#[derive(Debug, Clone, PartialEq)]
pub struct EventHandler {
    /// Event name (the identifier after `on`).
    pub event:        Spanned<String>,
    /// Optional event parameters, e.g. `BlinkerTimeout(duration: duration_ms where duration >= 500)`.
    pub event_params: Vec<EventParam>,
    /// Optional top-level guard, e.g. `on GapClear where blind_spot_clear && gap_sufficient`.
    pub guard:        Option<Expr>,
    /// Target of the transition.
    pub target:       TransitionTarget,
    /// Actions in the optional `{ ... }` block following the arrow.
    pub actions:      Vec<ActionStmt>,
    /// Span of the whole handler.
    pub span:         Span,
}

/// Transition target — either a state name or the `unhandled` keyword.
///
/// `unhandled` is the explicit opt-out from the SG001 completeness check;
/// it tells the verifier "yes, we know this event isn't handled here, and
/// that's intentional".
#[derive(Debug, Clone, PartialEq)]
pub enum TransitionTarget {
    /// Target state name.
    State(Spanned<String>),
    /// The `unhandled` keyword (span of the keyword itself).
    Unhandled(Span),
}

/// A parameter of an event, e.g. `duration: duration_ms where duration >= 500`.
#[derive(Debug, Clone, PartialEq)]
pub struct EventParam {
    /// Parameter name.
    pub name:  Spanned<String>,
    /// Parameter type.
    pub ty:    Spanned<String>,
    /// Optional `where` guard scoped to this parameter.
    pub guard: Option<Expr>,
    /// Span of the parameter.
    pub span:  Span,
}

/// A `do actuator_name(args...)` action statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionStmt {
    /// Actuator name being invoked.
    pub actuator: Spanned<String>,
    /// Argument expressions.
    pub args:     Vec<Expr>,
    /// Span of the whole statement.
    pub span:     Span,
}

/// Guard expressions and action arguments.
///
/// The full expression grammar is intentionally small — it's only used in
/// `where` guards and as actuator arguments, both of which are
/// short-circuit boolean and primitive constants in practice. Adding
/// arithmetic would expand the surface area and complicate TLA+ codegen
/// without serving any example program in the spec.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Literal value.
    Lit(Spanned<Lit>),
    /// Identifier reference (typically a sensor or event-parameter name).
    Ident(Spanned<String>),
    /// Unary operation (`!expr`).
    Unary {
        /// Operator.
        op:   UnaryOp,
        /// Operand.
        expr: Box<Expr>,
        /// Span covering the whole expression.
        span: Span,
    },
    /// Binary operation.
    Binary {
        /// Operator.
        op:   BinaryOp,
        /// Left operand.
        lhs:  Box<Expr>,
        /// Right operand.
        rhs:  Box<Expr>,
        /// Span covering the whole expression.
        span: Span,
    },
}

impl Expr {
    /// Span of the entire expression, regardless of variant.
    pub fn span(&self) -> &Span {
        match self {
            Expr::Lit(s)   => &s.span,
            Expr::Ident(s) => &s.span,
            Expr::Unary  { span, .. } => span,
            Expr::Binary { span, .. } => span,
        }
    }
}

/// Literal values usable in expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    /// Boolean literal.
    Bool(bool),
    /// Integer literal.
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal (used as an actuator argument; see `alert_driver`).
    Str(String),
}

/// Unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// Logical negation (`!`).
    Not,
}

/// Binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    /// Logical AND (`&&`).
    And,
    /// Logical OR (`||`).
    Or,
    /// Equality (`==`).
    Eq,
    /// Inequality (`!=`).
    Neq,
    /// Less-than (`<`).
    Lt,
    /// Less-than-or-equal (`<=`).
    Le,
    /// Greater-than (`>`).
    Gt,
    /// Greater-than-or-equal (`>=`).
    Ge,
}
