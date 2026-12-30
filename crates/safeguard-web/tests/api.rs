//! Black-box tests for the dashboard's HTTP surface.
//!
//! We do not spin up a real listener; we drive the router directly via
//! `tower::ServiceExt::oneshot`. Each test is one full request/response
//! cycle, which catches the things a unit test on `compile()` cannot:
//! status codes, content types, JSON wire shape, routing, and CORS.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::{
    body::{Body, Bytes},
    http::{header, Method, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt; // for `Router::oneshot`

use safeguard_web::{app, BUNDLED_EXAMPLES};

/// Convenience: send a single request through the router and collect
/// the full response body.
async fn send(router: Router, req: Request<Body>) -> (StatusCode, Vec<u8>, Vec<(String, String)>) {
    let resp = router.oneshot(req).await.expect("router did not panic");
    let status = resp.status();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body: Bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, body.to_vec(), headers)
}

fn json_value(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("response body must be valid JSON")
}

// ─── Static asset routes ─────────────────────────────────────────────

#[tokio::test]
async fn serves_index_html_at_root() {
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let (status, body, headers) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8(body).unwrap();
    assert!(body.contains("<title>Safeguard"));
    assert!(headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.starts_with("text/html")));
}

#[tokio::test]
async fn serves_css_and_js() {
    for (path, ct_prefix) in &[
        ("/style.css", "text/css"),
        ("/app.js", "application/javascript"),
        ("/simulator.js", "application/javascript"),
    ] {
        let req = Request::builder().uri(*path).body(Body::empty()).unwrap();
        let (status, _, headers) = send(app(), req).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "content-type" && v.starts_with(*ct_prefix)),
            "{path} must serve {ct_prefix}, got headers={headers:?}"
        );
    }
}

#[tokio::test]
async fn unknown_path_is_404() {
    let req = Request::builder().uri("/nope").body(Body::empty()).unwrap();
    let (status, _, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ─── API: /api/health ────────────────────────────────────────────────

#[tokio::test]
async fn health_endpoint_returns_ok() {
    let req = Request::builder()
        .uri("/api/health")
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"ok");
}

// ─── API: /api/examples ──────────────────────────────────────────────

#[tokio::test]
async fn examples_lists_all_four_bundled_programs() {
    let req = Request::builder()
        .uri("/api/examples")
        .body(Body::empty())
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    let v = json_value(&body);
    let arr = v
        .get("examples")
        .and_then(|a| a.as_array())
        .expect("examples array");
    assert_eq!(arr.len(), BUNDLED_EXAMPLES.len());
    let names: Vec<&str> = arr
        .iter()
        .map(|e| e.get("name").and_then(|n| n.as_str()).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "traffic_light",
            "autopilot_lane_change",
            "rocket_abort_system",
            "elevator_controller",
        ]
    );
    // Source must be returned verbatim — no trimming.
    let traffic_light_src = arr[0].get("source").and_then(|s| s.as_str()).unwrap();
    assert_eq!(traffic_light_src, BUNDLED_EXAMPLES[0].1);
}

// ─── API: /api/compile ───────────────────────────────────────────────

#[tokio::test]
async fn compile_clean_program_returns_artefacts() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/compile")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "source": BUNDLED_EXAMPLES[0].1 }).to_string(),
        ))
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    let v = json_value(&body);
    assert_eq!(v.get("ok"), Some(&Value::Bool(true)));
    assert_eq!(v.get("stage"), Some(&Value::String("ok".into())));
    let arts = v.get("artefacts").expect("artefacts present on clean");
    assert!(arts
        .get("c_header")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("SAFEGUARD_FSM_H"));
    assert!(arts
        .get("tla")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("MODULE Safeguard"));
    assert!(arts
        .get("dot")
        .unwrap()
        .as_str()
        .unwrap()
        .starts_with("digraph"));
}

#[tokio::test]
async fn compile_rocket_returns_sg001_and_sg009_with_no_artefacts() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/compile")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "source": BUNDLED_EXAMPLES[2].1 }).to_string(),
        ))
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    let v = json_value(&body);
    assert_eq!(v.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(v.get("stage"), Some(&Value::String("verify".into())));
    assert_eq!(v.get("artefacts"), Some(&Value::Null));
    let codes: Vec<&str> = v
        .get("diagnostics")
        .and_then(|d| d.as_array())
        .unwrap()
        .iter()
        .map(|d| d.get("code").and_then(|c| c.as_str()).unwrap())
        .collect();
    assert!(codes.contains(&"SG001"), "got codes={codes:?}");
    assert!(codes.contains(&"SG009"), "got codes={codes:?}");
}

#[tokio::test]
async fn compile_unparseable_input_returns_parse_stage_error() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/compile")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "source": "@@@ not safeguard at all" }).to_string(),
        ))
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    assert_eq!(status, StatusCode::OK);
    let v = json_value(&body);
    assert_eq!(v.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(v.get("stage"), Some(&Value::String("parse".into())));
    assert_eq!(v.get("artefacts"), Some(&Value::Null));
    let diags = v.get("diagnostics").and_then(|d| d.as_array()).unwrap();
    assert!(!diags.is_empty());
    assert!(diags
        .iter()
        .all(|d| d.get("code").and_then(|c| c.as_str()) == Some("parse")));
}

#[tokio::test]
async fn compile_rejects_non_json_body() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/compile")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("not json"))
        .unwrap();
    let (status, _, _) = send(app(), req).await;
    // axum's Json extractor returns 415 for the wrong content-type and
    // 400/422 for malformed JSON; we accept any 4xx here — the point of
    // the test is that bad input does not get to the compiler.
    assert!(status.is_client_error(), "got {status}");
}

// ─── Simulator ───────────────────────────────────────────────────────

async fn simulate(example: usize, script: &str) -> (StatusCode, Value) {
    let body = json!({ "source": BUNDLED_EXAMPLES[example].1, "script": script });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/simulate")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, body, _) = send(app(), req).await;
    (status, json_value(&body))
}

#[tokio::test]
async fn simulate_replays_a_scenario() {
    let (status, r) = simulate(1, "DriverRequestLaneChange BlinkerTimeout(300)").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["state"], "Signalling");
    assert_eq!(r["steps"][0]["calls"], json!(["set_blinker(true)"]));
    assert_eq!(r["steps"][1]["outcome"], "guards_failed");
}

#[tokio::test]
async fn simulate_runs_programs_that_fail_verification() {
    let (status, r) = simulate(2, "StartCountdown Ignite LiftOff AbortCommand").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["state"], "Flight");
    assert_eq!(r["steps"][3]["outcome"], "no_handler");
}

#[tokio::test]
async fn simulate_explains_bad_input() {
    let (status, r) = simulate(0, "Tmier").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r["error"].as_str().unwrap().contains("no event `Tmier`"));
}
