//! Library entry for `safeguard-web` — the axum-based dashboard that
//! exposes the Safeguard compiler over HTTP.
//!
//! Splitting this out from `main.rs` has one purpose: the integration
//! tests under `tests/api.rs` need to call the router directly, without
//! binding a real TCP port. That gives a deterministic, sub-millisecond
//! request/response cycle (`tower::ServiceExt::oneshot`) instead of a
//! flaky `127.0.0.1:0` round-trip.
//!
//! ## Public surface
//!
//! - [`app`] — build a configured [`axum::Router`]. The binary calls
//!   this, the tests call this; there is no other way to construct one.
//! - [`compile`] — the pure pipeline function. Takes a source string,
//!   runs parse → IR → verify → (codegen if clean), returns a
//!   [`CompileResponse`]. Has no I/O and no async, so it is trivially
//!   testable on its own.
//! - [`BUNDLED_EXAMPLES`] — the same four `.sg` files the CLI bundles,
//!   served from `GET /api/examples` so the dashboard's "Load example"
//!   dropdown matches `cargo run -p safeguard-cli`.
//!
//! ## Why the response shape splits text and structure
//!
//! `CompileResponse` carries the diagnostics **twice**: once as
//! `diagnostics_text` (a pre-rendered codespan-style string) and once
//! as `diagnostics: Vec<JsonDiagnostic>` (structured spans + codes).
//! The text form is what the dashboard's `<pre>` shows verbatim; the
//! structured form is what the textarea-side highlighter consumes.
//! Computing the text in the server (rather than reconstructing it in
//! JavaScript) guarantees the dashboard output is byte-identical to
//! `safeguard check`, which is the contract a reviewer expects from
//! "compile in your browser".

#![forbid(unsafe_code)]

use std::sync::Arc;

use axum::{
    extract::State,
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use codespan_reporting::diagnostic::{Diagnostic as CDiag, Label as CLabel};
use codespan_reporting::files::SimpleFiles;
use codespan_reporting::term::{self, termcolor::NoColor, Config};
use serde::{Deserialize, Serialize};
use tower_http::cors::{Any, CorsLayer};

use safeguard_codegen_c::{render as render_c, CFiles};
use safeguard_codegen_dot::render as render_dot;
use safeguard_codegen_tlaplus::render as render_tla;
use safeguard_ir::{HandlerOrigin, Ir, TransitionTargetRef};
use safeguard_parser::{parse, ParseError};
use safeguard_sim::{event_params, Command, Outcome, SimError, Simulator};
use safeguard_types::{
    has_errors, render as render_diags_plain, verify, Diagnostic, ErrorCode, LabelStyle, Severity,
};

// ─── Bundled static assets ───────────────────────────────────────────

/// Single-page dashboard HTML. Embedded so the binary deploys as one
/// file with no `static/` directory to ship alongside.
const INDEX_HTML: &str = include_str!("static/index.html");
/// Dashboard CSS. Hand-written, no framework — readable in one screen.
const STYLE_CSS: &str = include_str!("static/style.css");
/// Dashboard JavaScript. Vanilla ES2020, no build step.
const APP_JS: &str = include_str!("static/app.js");
/// The simulator tab.
const SIMULATOR_JS: &str = include_str!("static/simulator.js");

/// The four `.sg` examples the CLI ships with, exposed verbatim through
/// `GET /api/examples`. `include_str!` resolves at compile time, so the
/// binary genuinely contains the source — no filesystem dependency at
/// run time.
pub const BUNDLED_EXAMPLES: &[(&str, &str)] = &[
    (
        "traffic_light",
        include_str!("../../../examples/traffic_light.sg"),
    ),
    (
        "autopilot_lane_change",
        include_str!("../../../examples/autopilot_lane_change.sg"),
    ),
    (
        "rocket_abort_system",
        include_str!("../../../examples/rocket_abort_system.sg"),
    ),
    (
        "elevator_controller",
        include_str!("../../../examples/elevator_controller.sg"),
    ),
];

// ─── JSON request / response types ───────────────────────────────────

/// POST body for `/api/compile`.
#[derive(Debug, Deserialize)]
pub struct CompileRequest {
    /// Raw `.sg` source. Must be valid UTF-8 (axum's `Json` extractor
    /// enforces this).
    pub source: String,
}

/// Response shape for `/api/compile`. See module docs for why
/// `diagnostics_text` and `diagnostics` are both present.
#[derive(Debug, Serialize)]
pub struct CompileResponse {
    /// `true` when the pipeline completed cleanly (parse + verify both
    /// passed) and `artefacts` is `Some`. `false` on any error.
    pub ok: bool,
    /// Pipeline stage that produced the result. `"parse"` and
    /// `"verify"` describe a failure; `"ok"` describes a clean build.
    pub stage: &'static str,
    /// Number of `Severity::Error` diagnostics. Convenience field so
    /// the dashboard can show "3 errors" without re-counting in JS.
    pub error_count: usize,
    /// Pre-rendered codespan-style diagnostic text, exactly what
    /// `safeguard check --no-color` would print. Empty string on a
    /// clean build.
    pub diagnostics_text: String,
    /// Structured diagnostic list for the textarea highlighter.
    pub diagnostics: Vec<JsonDiagnostic>,
    /// The machines, for drawing and simulating. Present whenever the
    /// program parses, so a broken design can still be explored.
    pub machines: Vec<JsonMachine>,
    /// Sensor names and types.
    pub sensors: Vec<JsonParam>,
    /// Generated artefacts. `None` if any diagnostic of severity
    /// `Error` was produced — partial-output is a footgun for a
    /// downstream firmware integrator.
    pub artefacts: Option<Artefacts>,
}

/// Structured form of a single diagnostic. Spans are byte offsets into
/// the original source, identical to the underlying `Range<usize>`.
#[derive(Debug, Serialize)]
pub struct JsonDiagnostic {
    /// `"error"` or `"warning"`.
    pub severity: &'static str,
    /// Five-character code (`SG001`..`SG013`) for verifier diagnostics,
    /// or `"parse"` for parser-stage errors.
    pub code: String,
    /// One-line headline message.
    pub message: String,
    /// Inclusive byte offset of the primary label's start.
    pub span_start: usize,
    /// Exclusive byte offset of the primary label's end.
    pub span_end: usize,
}

/// The four generated artefacts. Always emitted as a group: a partial
/// set would let a caller forget to refresh one and ship inconsistent
/// outputs.
#[derive(Debug, Serialize)]
pub struct Artefacts {
    /// Contents of `safeguard_fsm.h`.
    pub c_header: String,
    /// Contents of `safeguard_fsm.c`.
    pub c_source: String,
    /// Contents of `Safeguard.tla`.
    pub tla: String,
    /// Contents of `Safeguard.dot`.
    pub dot: String,
}

/// A name with its declared type.
#[derive(Debug, Serialize)]
pub struct JsonParam {
    /// Sensor or parameter name.
    pub name: String,
    /// Declared type.
    pub ty: String,
}

/// One machine, as the dashboard draws it.
#[derive(Debug, Serialize)]
pub struct JsonMachine {
    /// Machine name.
    pub name: String,
    /// State names in source order.
    pub states: Vec<String>,
    /// The initial state, if there is one.
    pub initial: Option<String>,
    /// Every event with its parameters.
    pub events: Vec<JsonEvent>,
    /// Every transition that leads to a state.
    pub transitions: Vec<JsonTransition>,
}

/// An event a machine reacts to.
#[derive(Debug, Serialize)]
pub struct JsonEvent {
    /// Event name.
    pub name: String,
    /// Its parameters.
    pub params: Vec<JsonParam>,
}

/// One arrow in the diagram.
#[derive(Debug, Serialize)]
pub struct JsonTransition {
    /// Source state.
    pub from: String,
    /// Target state.
    pub to: String,
    /// Event name.
    pub event: String,
    /// Whether it comes from the `global` block.
    pub global: bool,
}

/// POST body for `/api/simulate`.
#[derive(Debug, Deserialize)]
pub struct SimulateRequest {
    /// Raw `.sg` source.
    pub source: String,
    /// Machine to run. Defaults to the first.
    pub machine: Option<String>,
    /// The whole scenario so far, in `safeguard simulate --events` syntax.
    /// The server keeps no session: it replays from the start each time.
    #[serde(default)]
    pub script: String,
}

/// Response for `/api/simulate`.
#[derive(Debug, Serialize)]
pub struct SimulateResponse {
    /// Current state.
    pub state: String,
    /// Actuator calls made on start-up.
    pub initial_calls: Vec<String>,
    /// One entry per event delivered.
    pub steps: Vec<JsonStep>,
    /// `requires` clauses the sensors currently break.
    pub broken_requirements: Vec<String>,
}

/// One simulated event.
#[derive(Debug, Serialize)]
pub struct JsonStep {
    /// Event name.
    pub event: String,
    /// State before.
    pub from: String,
    /// State after.
    pub to: String,
    /// `"moved"`, `"ignored"`, `"guards_failed"` or `"no_handler"`.
    pub outcome: &'static str,
    /// Actuator calls, in order.
    pub calls: Vec<String>,
}

/// Body of a 422 from `/api/simulate`.
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    /// What went wrong, in plain words.
    pub error: String,
}

/// Longest scenario `/api/simulate` replays, in commands.
const MAX_COMMANDS: usize = 10_000;

/// Response for `GET /api/examples`. A simple wrapper rather than a
/// bare array so future fields (e.g. a `description`) can be added
/// without breaking clients.
#[derive(Debug, Serialize)]
pub struct ExamplesResponse {
    /// One entry per bundled example.
    pub examples: Vec<ExampleEntry>,
}

/// One bundled example.
#[derive(Debug, Serialize)]
pub struct ExampleEntry {
    /// Short slug matching the `.sg` filename without extension.
    pub name: String,
    /// Full source.
    pub source: String,
}

// ─── Router construction ─────────────────────────────────────────────

/// Build the dashboard's [`Router`], wired with CORS and the static
/// asset handlers. The binary calls this and serves it; tests call it
/// and drive requests through `tower::ServiceExt::oneshot`.
///
/// CORS is permissive (`Any`) because the dashboard runs locally and
/// must work when a developer opens it from `file://`, a localhost
/// port, or a teammate's tunneled URL. The endpoint exposes only the
/// compiler — there is no authentication surface to protect.
pub fn app() -> Router {
    let shared = Arc::new(AppState {});

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/", get(serve_index))
        .route("/style.css", get(serve_css))
        .route("/app.js", get(serve_js))
        .route("/simulator.js", get(serve_simulator_js))
        .route("/api/health", get(health))
        .route("/api/examples", get(examples))
        .route("/api/compile", post(compile_handler))
        .route("/api/simulate", post(simulate_handler))
        .with_state(shared)
        .layer(cors)
}

/// Application state. Currently empty — the compiler is stateless. The
/// `Arc` wrapper is in place so a future addition (a build cache, an
/// upload-size meter) can be slotted in without changing every
/// handler's signature.
#[derive(Debug)]
pub struct AppState {}

// ─── Static-asset handlers ───────────────────────────────────────────

async fn serve_index() -> Response {
    static_response(INDEX_HTML, "text/html; charset=utf-8")
}

async fn serve_css() -> Response {
    static_response(STYLE_CSS, "text/css; charset=utf-8")
}

async fn serve_js() -> Response {
    static_response(APP_JS, "application/javascript; charset=utf-8")
}

async fn serve_simulator_js() -> Response {
    static_response(SIMULATOR_JS, "application/javascript; charset=utf-8")
}

/// Common construction for the static handlers: 200 OK, the
/// embedded body, an explicit `Content-Type`, and a long browser cache
/// header (since the assets change only when the binary is rebuilt).
fn static_response(body: &'static str, content_type: &'static str) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    resp
}

// ─── API handlers ────────────────────────────────────────────────────

async fn health() -> &'static str {
    "ok"
}

async fn examples() -> Json<ExamplesResponse> {
    let examples = BUNDLED_EXAMPLES
        .iter()
        .map(|(name, src)| ExampleEntry {
            name: (*name).to_string(),
            source: (*src).to_string(),
        })
        .collect();
    Json(ExamplesResponse { examples })
}

async fn compile_handler(
    State(_state): State<Arc<AppState>>,
    Json(req): Json<CompileRequest>,
) -> Json<CompileResponse> {
    Json(compile(&req.source))
}

async fn simulate_handler(Json(req): Json<SimulateRequest>) -> Response {
    match simulate(&req) {
        Ok(result) => Json(result).into_response(),
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse { error }),
        )
            .into_response(),
    }
}

/// Replay a scenario from the start and describe every step.
pub fn simulate(req: &SimulateRequest) -> Result<SimulateResponse, String> {
    let program = parse(&req.source).map_err(|_| "the program does not parse".to_string())?;
    let ir = Ir::from_program(&program);
    let text = |e: SimError| e.to_string();
    let commands = Command::parse_script(&req.script).map_err(text)?;
    if commands.len() > MAX_COMMANDS {
        return Err(format!(
            "a scenario can have at most {MAX_COMMANDS} commands"
        ));
    }
    let mut sim = Simulator::new(&ir, req.machine.as_deref()).map_err(text)?;
    let calls = |calls: &[safeguard_sim::Call]| calls.iter().map(ToString::to_string).collect();
    let initial_calls = calls(sim.initial_calls());
    let mut steps = Vec::new();
    for command in &commands {
        if let Some(step) = sim.run(command).map_err(text)? {
            steps.push(JsonStep {
                calls: calls(&step.calls),
                event: step.event,
                from: step.from,
                to: step.to,
                outcome: match step.outcome {
                    Outcome::Moved => "moved",
                    Outcome::Ignored => "ignored",
                    Outcome::GuardsFailed => "guards_failed",
                    Outcome::NoHandler => "no_handler",
                },
            });
        }
    }
    Ok(SimulateResponse {
        state: sim.state().to_string(),
        initial_calls,
        steps,
        broken_requirements: sim.broken_requirements(),
    })
}

fn sensors_to_json(ir: &Ir) -> Vec<JsonParam> {
    ir.sensors
        .iter()
        .map(|s| JsonParam {
            name: s.name.value.clone(),
            ty: s.ty.value.clone(),
        })
        .collect()
}

fn machines_to_json(ir: &Ir) -> Vec<JsonMachine> {
    ir.machines
        .iter()
        .map(|m| {
            let name = |ix| m.state(ix).name.value.clone();
            JsonMachine {
                name: m.name.value.clone(),
                states: m.graph.node_indices().map(name).collect(),
                initial: m.initial.map(name),
                events: m
                    .events
                    .iter()
                    .map(|event| JsonEvent {
                        name: event.clone(),
                        params: event_params(m, event)
                            .iter()
                            .map(|p| JsonParam {
                                name: p.name.value.clone(),
                                ty: p.ty.value.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
                transitions: m
                    .graph
                    .node_indices()
                    .flat_map(|ix| m.state(ix).transitions.iter().map(move |t| (ix, t)))
                    .filter_map(|(ix, t)| match t.target {
                        TransitionTargetRef::State(to) => Some(JsonTransition {
                            from: name(ix),
                            to: name(to),
                            event: t.event.value.clone(),
                            global: t.origin == HandlerOrigin::Global,
                        }),
                        _ => None,
                    })
                    .collect(),
            }
        })
        .collect()
}

// ─── The pipeline ────────────────────────────────────────────────────

/// Run the full Safeguard pipeline on a source string and return a
/// [`CompileResponse`]. No I/O, no async, no global state — calling
/// this twice with the same input produces byte-identical results.
///
/// The function never panics on user input. A parse failure short-
/// circuits before IR construction (running the verifier on a failed
/// parse would surface meaningless cascade errors); a verifier failure
/// short-circuits before code generation (a "broken program's C" is
/// the worst kind of partial output).
pub fn compile(source: &str) -> CompileResponse {
    let program = match parse(source) {
        Ok(p) => p,
        Err(errs) => return parse_failed(source, &errs),
    };

    let ir = Ir::from_program(&program);
    let diags = verify(&ir);

    if has_errors(&diags) {
        return verify_failed(source, &ir, &diags);
    }

    let CFiles {
        header,
        source: c_src,
    } = render_c(&ir);
    let tla = render_tla(&ir);
    let dot = render_dot(&ir);

    CompileResponse {
        ok: true,
        stage: "ok",
        error_count: 0,
        diagnostics_text: render_diags_plain(&diags, "input.sg", source),
        diagnostics: diags.iter().map(verifier_to_json).collect(),
        machines: machines_to_json(&ir),
        sensors: sensors_to_json(&ir),
        artefacts: Some(Artefacts {
            c_header: header,
            c_source: c_src,
            tla,
            dot,
        }),
    }
}

fn parse_failed(source: &str, errs: &[ParseError]) -> CompileResponse {
    CompileResponse {
        ok: false,
        stage: "parse",
        error_count: errs.len(),
        diagnostics_text: render_parse_errors(source, errs),
        diagnostics: errs.iter().map(parse_to_json).collect(),
        machines: vec![],
        sensors: vec![],
        artefacts: None,
    }
}

fn verify_failed(source: &str, ir: &Ir, diags: &[Diagnostic]) -> CompileResponse {
    let n = diags
        .iter()
        .filter(|d| matches!(d.severity, Severity::Error))
        .count();
    CompileResponse {
        ok: false,
        stage: "verify",
        error_count: n,
        diagnostics_text: render_diags_plain(diags, "input.sg", source),
        diagnostics: diags.iter().map(verifier_to_json).collect(),
        machines: machines_to_json(ir),
        sensors: sensors_to_json(ir),
        artefacts: None,
    }
}

// ─── Structured-diagnostic mappers ───────────────────────────────────

fn verifier_to_json(d: &Diagnostic) -> JsonDiagnostic {
    let primary = d
        .labels
        .iter()
        .find(|l| matches!(l.style, LabelStyle::Primary))
        .or_else(|| d.labels.first());
    let (start, end) = match primary {
        Some(l) => (l.span.start, l.span.end),
        None => (0, 0),
    };
    JsonDiagnostic {
        severity: severity_str(d.severity),
        code: error_code_str(d.code).to_string(),
        message: d.message.clone(),
        span_start: start,
        span_end: end,
    }
}

fn parse_to_json(e: &ParseError) -> JsonDiagnostic {
    let span = e.span();
    JsonDiagnostic {
        severity: "error",
        code: "parse".to_string(),
        message: e.to_string(),
        span_start: span.start,
        span_end: span.end,
    }
}

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

fn error_code_str(c: ErrorCode) -> &'static str {
    c.as_str()
}

// ─── Parser-error rendering ──────────────────────────────────────────

/// Render parse errors with `codespan-reporting` in the same shape the
/// CLI uses, but always plain (no ANSI) — the dashboard runs the bytes
/// through a `<pre>`, not a terminal. Mirrors `cmd_check` in the CLI,
/// kept inline rather than shared so the web crate does not have to
/// depend on the CLI binary crate.
fn render_parse_errors(source: &str, errs: &[ParseError]) -> String {
    let mut files = SimpleFiles::new();
    let file_id = files.add("input.sg".to_string(), source.to_string());
    let config = Config::default();

    let cdiags: Vec<CDiag<usize>> = errs
        .iter()
        .map(|e| {
            CDiag::error()
                .with_message(e.to_string())
                .with_labels(vec![CLabel::primary(file_id, e.span().clone())])
        })
        .collect();

    let mut buf: NoColor<Vec<u8>> = NoColor::new(Vec::new());
    for d in &cdiags {
        // `term::emit` only fails on a broken writer; a `Vec` writer
        // does not fail. Ignoring the result keeps the function panic-
        // free in library code.
        let _ = term::emit(&mut buf, &config, &files, d);
    }
    String::from_utf8_lossy(&buf.into_inner()).into_owned()
}

// ─── Unit tests ──────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn clean_traffic_light_compiles_with_all_four_artefacts() {
        let src = BUNDLED_EXAMPLES[0].1;
        let r = compile(src);
        assert!(r.ok);
        assert_eq!(r.stage, "ok");
        assert_eq!(r.error_count, 0);
        let a = r
            .artefacts
            .expect("artefacts must be present on clean build");
        assert!(a.c_header.contains("SAFEGUARD_FSM_H"));
        assert!(a.c_source.contains("sg_traffic_light_init"));
        assert!(a.tla.contains("TrafficLight_Init"));
        assert!(a.dot.starts_with("digraph"));
    }

    #[test]
    fn rocket_trips_sg001_and_sg009() {
        let src = BUNDLED_EXAMPLES[2].1;
        let r = compile(src);
        assert!(!r.ok);
        assert_eq!(r.stage, "verify");
        assert!(
            r.artefacts.is_none(),
            "verify failure must not leak partial artefacts"
        );
        let codes: Vec<&str> = r.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"SG001"));
        assert!(codes.contains(&"SG009"));
        assert!(r.diagnostics_text.contains("error[SG001]"));
        assert!(r.diagnostics_text.contains("error[SG009]"));
    }

    #[test]
    fn parse_failure_short_circuits_before_verify() {
        let r = compile("state_machine { this is not valid syntax");
        assert!(!r.ok);
        assert_eq!(r.stage, "parse");
        assert_eq!(r.error_count, r.diagnostics.len());
        assert!(r.artefacts.is_none());
        assert!(r.diagnostics.iter().all(|d| d.code == "parse"));
    }

    #[test]
    fn compile_is_deterministic() {
        let src = BUNDLED_EXAMPLES[1].1;
        let r1 = compile(src);
        let r2 = compile(src);
        let a1 = r1.artefacts.expect("clean");
        let a2 = r2.artefacts.expect("clean");
        assert_eq!(a1.c_header, a2.c_header);
        assert_eq!(a1.c_source, a2.c_source);
        assert_eq!(a1.tla, a2.tla);
        assert_eq!(a1.dot, a2.dot);
    }

    #[test]
    fn bundled_examples_cover_clean_and_broken() {
        let names: Vec<&str> = BUNDLED_EXAMPLES.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "traffic_light",
                "autopilot_lane_change",
                "rocket_abort_system",
                "elevator_controller",
            ]
        );
    }
}
