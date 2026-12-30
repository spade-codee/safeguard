//! Runs a Safeguard state machine step by step.
//!
//! The simulator follows the same rules as the generated C: handlers for an
//! event are tried in source order, a transition runs the source state's
//! `exit` actions, its own actions, then the target's `entry` actions, and an
//! event nothing handles goes to the fault hook. The `simulator_matches_c`
//! test in `safeguard-tests` holds the two to that by running both on random
//! event sequences.
//!
//! Programs that fail verification can be simulated too. Watching a machine
//! get stuck is often the quickest way to understand an SG009.
//!
//! ```
//! use safeguard_ir::Ir;
//! use safeguard_sim::{Command, Simulator};
//!
//! let program = safeguard_parser::parse(
//!     "state_machine Toggle {
//!          initial state Off { on Press -> On  }
//!          state         On  { on Press -> Off }
//!      }",
//! ).expect("parses");
//! let ir = Ir::from_program(&program);
//! let mut sim = Simulator::new(&ir, None).expect("has an initial state");
//! for command in Command::parse_script("Press").expect("valid script") {
//!     sim.run(&command).expect("known event");
//! }
//! assert_eq!(sim.state(), "On");
//! ```

use std::collections::BTreeMap;
use std::fmt;

use petgraph::graph::NodeIndex;
use safeguard_ir::{Ir, Machine, Transition, TransitionTargetRef};
use safeguard_parser::ast::{
    ActionStmt, BinaryOp, EventParam, Expr, Lit, NumLit, RequiresConstraint, UnaryOp,
};
use thiserror::Error;

/// A sensor reading, event parameter or action argument.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `true` or `false`.
    Bool(bool),
    /// Any numeric type. Units such as `speed_kph` are not tracked.
    Number(f64),
    /// Text, used in action arguments.
    Text(String),
}

impl Value {
    /// The value a sensor holds until it is set.
    fn default_for(ty: &str) -> Self {
        match ty {
            "bool" => Value::Bool(false),
            "string" => Value::Text(String::new()),
            _ => Value::Number(0.0),
        }
    }

    fn parse(text: &str, ty: &str) -> Option<Self> {
        match ty {
            "bool" => text.parse().ok().map(Value::Bool),
            "string" => Some(Value::Text(text.to_string())),
            _ => text
                .parse()
                .ok()
                .filter(|n: &f64| n.is_finite())
                .map(Value::Number),
        }
    }

    fn number(&self) -> Result<f64, SimError> {
        match self {
            Value::Bool(b) => Ok(f64::from(u8::from(*b))),
            Value::Number(n) => Ok(*n),
            Value::Text(t) => Err(SimError::TextInGuard(t.clone())),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => write!(f, "{n}"),
            Value::Text(t) => write!(f, "{t:?}"),
        }
    }
}

/// Why a command could not be run.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum SimError {
    /// The program has no machine with this name, or no machine at all.
    #[error("no state machine named `{0}`")]
    UnknownMachine(String),
    /// The machine has nowhere to start.
    #[error("machine `{0}` has no initial state")]
    NoInitialState(String),
    /// The machine never mentions this event.
    #[error("machine `{machine}` has no event `{event}` (it has: {known})")]
    UnknownEvent {
        /// Machine name.
        machine: String,
        /// The event asked for.
        event: String,
        /// Every event the machine knows.
        known: String,
    },
    /// No such sensor.
    #[error("no sensor named `{0}`")]
    UnknownSensor(String),
    /// A value did not suit the declared type.
    #[error("`{value}` is not a valid `{ty}` for `{name}`")]
    BadValue {
        /// Sensor or parameter name.
        name: String,
        /// Its declared type.
        ty: String,
        /// The text given.
        value: String,
    },
    /// Wrong number or names of event parameters.
    #[error("event `{event}` takes {expected}")]
    BadParameters {
        /// Event name.
        event: String,
        /// The parameters it declares.
        expected: String,
    },
    /// A guard or action uses an undeclared name (SG010).
    #[error("`{0}` is not a declared sensor or event parameter")]
    UnknownName(String),
    /// A guard compares text, which the language does not support.
    #[error("text {0:?} cannot be used in a guard")]
    TextInGuard(String),
    /// The script could not be read.
    #[error("cannot read `{0}`: use `Event`, `Event(value)` or `sensor=value`")]
    BadScript(String),
}

/// One line of a scenario.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `sensor=value`
    Set {
        /// Sensor name.
        sensor: String,
        /// The value, still as text.
        value: String,
    },
    /// `Event`, `Event(5)` or `Event(duration=5)`
    Send {
        /// Event name.
        event: String,
        /// Arguments as text, each with its name if one was given.
        args: Vec<(Option<String>, String)>,
    },
}

impl Command {
    /// Read a scenario: commands separated by spaces, commas, semicolons or
    /// new lines. `#` starts a comment.
    pub fn parse_script(script: &str) -> Result<Vec<Command>, SimError> {
        let mut commands = Vec::new();
        for line in script.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let mut item = String::new();
            let mut depth = 0_usize;
            for c in line.chars() {
                match c {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                if depth == 0 && (c.is_whitespace() || c == ',' || c == ';') {
                    commands.extend(Self::parse_item(&item)?);
                    item.clear();
                } else {
                    item.push(c);
                }
            }
            commands.extend(Self::parse_item(&item)?);
        }
        Ok(commands)
    }

    fn parse_item(item: &str) -> Result<Option<Command>, SimError> {
        if item.is_empty() {
            return Ok(None);
        }
        let bad = || SimError::BadScript(item.to_string());
        let is_name =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let command = if let Some((event, rest)) = item.split_once('(') {
            let inner = rest.strip_suffix(')').ok_or_else(bad)?.trim();
            let args = if inner.is_empty() {
                Vec::new()
            } else {
                inner
                    .split(',')
                    .map(|arg| match arg.split_once('=') {
                        Some((name, value)) => {
                            (Some(name.trim().to_string()), value.trim().to_string())
                        }
                        None => (None, arg.trim().to_string()),
                    })
                    .collect()
            };
            Command::Send {
                event: event.to_string(),
                args,
            }
        } else if let Some((sensor, value)) = item.split_once('=') {
            Command::Set {
                sensor: sensor.to_string(),
                value: value.to_string(),
            }
        } else {
            Command::Send {
                event: item.to_string(),
                args: Vec::new(),
            }
        };
        let (Command::Set { sensor: name, .. } | Command::Send { event: name, .. }) = &command;
        if is_name(name) {
            Ok(Some(command))
        } else {
            Err(bad())
        }
    }
}

/// An actuator call made during a step.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// Actuator name.
    pub actuator: String,
    /// Evaluated arguments.
    pub args: Vec<Value>,
}

impl fmt::Display for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let args: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        write!(f, "{}({})", self.actuator, args.join(", "))
    }
}

/// How an event was dealt with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A transition fired. Its target may be the same state.
    Moved,
    /// The state marks the event `unhandled`, so nothing happens.
    Ignored,
    /// Handlers exist, but every guard was false. Goes to the fault hook.
    GuardsFailed,
    /// The state has no handler. Goes to the fault hook.
    NoHandler,
}

impl Outcome {
    /// Whether the generated C would call `safeguard_unhandled_event`.
    pub fn is_fault(self) -> bool {
        matches!(self, Outcome::GuardsFailed | Outcome::NoHandler)
    }
}

/// The result of one event.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// The event delivered.
    pub event: String,
    /// State before.
    pub from: String,
    /// State after.
    pub to: String,
    /// What happened.
    pub outcome: Outcome,
    /// Actuator calls, in order.
    pub calls: Vec<Call>,
}

/// A machine being run.
#[derive(Debug, Clone)]
pub struct Simulator<'a> {
    ir: &'a Ir,
    machine: &'a Machine,
    state: NodeIndex,
    sensors: BTreeMap<&'a str, Value>,
    initial_calls: Vec<Call>,
}

type Params<'a> = BTreeMap<&'a str, Value>;

impl<'a> Simulator<'a> {
    /// Start `machine`, or the program's first machine when `None`. Runs the
    /// initial state's `entry` actions. Sensors begin at `false` or 0.
    pub fn new(ir: &'a Ir, machine: Option<&str>) -> Result<Self, SimError> {
        let wanted = machine.unwrap_or("");
        let machine = ir
            .machines
            .iter()
            .find(|m| machine.map_or(true, |name| m.name.value == name))
            .ok_or_else(|| SimError::UnknownMachine(wanted.to_string()))?;
        let state = machine
            .initial
            .ok_or_else(|| SimError::NoInitialState(machine.name.value.clone()))?;
        let sensors = ir
            .sensors
            .iter()
            .map(|s| (s.name.value.as_str(), Value::default_for(&s.ty.value)))
            .collect();
        let mut sim = Self {
            ir,
            machine,
            state,
            sensors,
            initial_calls: Vec::new(),
        };
        sim.initial_calls = sim.calls(&machine.state(state).entry_actions, &Params::new())?;
        Ok(sim)
    }

    /// Name of the machine being run.
    pub fn machine(&self) -> &'a str {
        &self.machine.name.value
    }

    /// Name of the current state.
    pub fn state(&self) -> &'a str {
        &self.machine.state(self.state).name.value
    }

    /// Actuator calls made on start-up.
    pub fn initial_calls(&self) -> &[Call] {
        &self.initial_calls
    }

    /// Current sensor readings, by name.
    pub fn sensors(&self) -> &BTreeMap<&'a str, Value> {
        &self.sensors
    }

    /// Run one command. Setting a sensor returns `None`.
    pub fn run(&mut self, command: &Command) -> Result<Option<Step>, SimError> {
        match command {
            Command::Set { sensor, value } => {
                let decl = self
                    .ir
                    .sensors
                    .iter()
                    .find(|s| s.name.value == *sensor)
                    .ok_or_else(|| SimError::UnknownSensor(sensor.clone()))?;
                let value = parse_value(sensor, &decl.ty.value, value)?;
                self.sensors.insert(&decl.name.value, value);
                Ok(None)
            }
            Command::Send { event, args } => self.send(event, args).map(Some),
        }
    }

    fn send(&mut self, event: &str, args: &[(Option<String>, String)]) -> Result<Step, SimError> {
        if !self.machine.events.contains(event) {
            let known: Vec<&str> = self.machine.events.iter().map(String::as_str).collect();
            return Err(SimError::UnknownEvent {
                machine: self.machine().to_string(),
                event: event.to_string(),
                known: known.join(", "),
            });
        }
        let params = self.bind(event, args)?;
        let machine = self.machine;
        let source = machine.state(self.state);
        let mut step = Step {
            event: event.to_string(),
            from: source.name.value.clone(),
            to: source.name.value.clone(),
            outcome: Outcome::NoHandler,
            calls: Vec::new(),
        };
        for t in source.transitions.iter().filter(|t| t.event.value == event) {
            step.outcome = Outcome::GuardsFailed;
            if !self.enabled(t, &params)? {
                continue;
            }
            match &t.target {
                TransitionTargetRef::State(target) => {
                    let none = Params::new();
                    step.calls = self.calls(&source.exit_actions, &none)?;
                    step.calls.extend(self.calls(&t.actions, &params)?);
                    let entry = &machine.state(*target).entry_actions;
                    step.calls.extend(self.calls(entry, &none)?);
                    self.state = *target;
                    step.to = self.state().to_string();
                    step.outcome = Outcome::Moved;
                }
                TransitionTargetRef::Unhandled(_) => step.outcome = Outcome::Ignored,
                TransitionTargetRef::Undefined(_) => step.outcome = Outcome::NoHandler,
            }
            break;
        }
        Ok(step)
    }

    /// The parameters an event declares, or an empty slice.
    pub fn event_params(&self, event: &str) -> &'a [EventParam] {
        event_params(self.machine, event)
    }

    fn bind(&self, event: &str, args: &[(Option<String>, String)]) -> Result<Params<'a>, SimError> {
        let declared = self.event_params(event);
        let wrong = || {
            let list: Vec<String> = declared
                .iter()
                .map(|p| format!("{}: {}", p.name.value, p.ty.value))
                .collect();
            SimError::BadParameters {
                event: event.to_string(),
                expected: if list.is_empty() {
                    "no parameters".to_string()
                } else {
                    format!("({})", list.join(", "))
                },
            }
        };
        if args.len() != declared.len() {
            return Err(wrong());
        }
        let mut params = Params::new();
        for (position, (name, value)) in args.iter().enumerate() {
            let param = match name {
                Some(name) => declared.iter().find(|p| p.name.value == *name),
                None => declared.get(position),
            }
            .ok_or_else(wrong)?;
            let value = parse_value(&param.name.value, &param.ty.value, value)?;
            if params.insert(&param.name.value, value).is_some() {
                return Err(wrong());
            }
        }
        Ok(params)
    }

    fn enabled(&self, t: &Transition, params: &Params<'_>) -> Result<bool, SimError> {
        let guards = t.event_params.iter().filter_map(|p| p.guard.as_ref());
        for guard in guards.chain(&t.guard) {
            if self.eval(guard, params)?.number()? == 0.0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn calls(&self, actions: &[ActionStmt], params: &Params<'_>) -> Result<Vec<Call>, SimError> {
        actions
            .iter()
            .map(|a| {
                Ok(Call {
                    actuator: a.actuator.value.clone(),
                    args: a
                        .args
                        .iter()
                        .map(|e| self.eval(e, params))
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect()
    }

    fn eval(&self, e: &Expr, params: &Params<'_>) -> Result<Value, SimError> {
        Ok(match e {
            Expr::Lit(lit) => match &lit.value {
                Lit::Bool(b) => Value::Bool(*b),
                Lit::Int(i) => Value::Number(*i as f64),
                Lit::Float(f) => Value::Number(*f),
                Lit::Str(s) => Value::Text(s.clone()),
            },
            Expr::Ident(name) => params
                .get(name.value.as_str())
                .or_else(|| self.sensors.get(name.value.as_str()))
                .cloned()
                .ok_or_else(|| SimError::UnknownName(name.value.clone()))?,
            Expr::Unary {
                op: UnaryOp::Not,
                expr,
                ..
            } => Value::Bool(self.eval(expr, params)?.number()? == 0.0),
            Expr::Binary { op, lhs, rhs, .. } => {
                let l = self.eval(lhs, params)?.number()?;
                let r = self.eval(rhs, params)?.number()?;
                Value::Bool(match op {
                    BinaryOp::And => l != 0.0 && r != 0.0,
                    BinaryOp::Or => l != 0.0 || r != 0.0,
                    BinaryOp::Eq => l == r,
                    BinaryOp::Neq => l != r,
                    BinaryOp::Lt => l < r,
                    BinaryOp::Le => l <= r,
                    BinaryOp::Gt => l > r,
                    BinaryOp::Ge => l >= r,
                })
            }
        })
    }

    /// `requires` clauses of the current state that the sensors break.
    ///
    /// The generated C does not check these, so neither does a transition.
    /// They are reported because a scenario that breaks one is outside what
    /// the design assumes.
    pub fn broken_requirements(&self) -> Vec<String> {
        let state = self.machine.state(self.state);
        let mut broken = Vec::new();
        for clause in &state.requires {
            let name = clause.sensor.value.as_str();
            let Some(value) = self.sensors.get(name) else {
                continue;
            };
            let expected = match (&clause.constraint, value) {
                (RequiresConstraint::Bool(want), Value::Bool(have)) if want.value != *have => {
                    want.value.to_string()
                }
                (RequiresConstraint::Range { lo, hi, .. }, Value::Number(n))
                    if *n < bound(&lo.value) || *n > bound(&hi.value) =>
                {
                    format!("{}..{}", bound(&lo.value), bound(&hi.value))
                }
                _ => continue,
            };
            broken.push(format!("{name} is {value}, needs {expected}"));
        }
        broken
    }
}

/// The parameters `event` declares in `machine`, or an empty slice.
pub fn event_params<'a>(machine: &'a Machine, event: &str) -> &'a [EventParam] {
    machine
        .graph
        .node_indices()
        .flat_map(|nx| &machine.state(nx).transitions)
        .find(|t| t.event.value == event && !t.event_params.is_empty())
        .map_or(&[], |t| t.event_params.as_slice())
}

fn bound(n: &NumLit) -> f64 {
    match n {
        NumLit::Int(i) => *i as f64,
        NumLit::Float(f) => *f,
    }
}

fn parse_value(name: &str, ty: &str, value: &str) -> Result<Value, SimError> {
    Value::parse(value, ty).ok_or_else(|| SimError::BadValue {
        name: name.to_string(),
        ty: ty.to_string(),
        value: value.to_string(),
    })
}
