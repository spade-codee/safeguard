//! End-to-end CLI tests: spawn the actual `safeguard` binary and check
//! that the four subcommands behave correctly across success, failure,
//! and I/O-error paths.
//!
//! Cargo sets the `CARGO_BIN_EXE_safeguard` environment variable at
//! compile time for every integration test of the crate that owns the
//! `safeguard` bin target, so we can invoke the produced binary by
//! absolute path with no manual build step in the test setup.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_safeguard");

/// Repository root, derived once from the manifest dir. The integration
/// tests live in `crates/safeguard-cli/`, so the workspace root is two
/// `..` levels up.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repo root must exist")
}

fn example(name: &str) -> PathBuf {
    repo_root().join("examples").join(name)
}

/// Per-test temp directory under `target/test-tmp/<test-name>/`, wiped
/// before each run so a previous failure does not leak into a re-run.
fn fresh_tmp_dir(suffix: &str) -> PathBuf {
    let dir = repo_root().join("target").join("test-tmp").join(suffix);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create tmp dir");
    dir
}

#[test]
fn check_succeeds_on_clean_example() {
    let out = Command::new(BIN)
        .args(["check", "--no-color"])
        .arg(example("traffic_light.sg"))
        .output()
        .expect("run safeguard check");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ok"),
        "stderr did not contain `ok`: {}",
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn check_fails_on_rocket_with_sg001_and_sg009() {
    // The rocket example seeds SG001 (Flight missing AbortCommand) and
    // SG009 (deadlock SCC). Both must appear in the rendered output,
    // and exit code must be non-zero.
    let out = Command::new(BIN)
        .args(["check", "--no-color"])
        .arg(example("rocket_abort_system.sg"))
        .output()
        .expect("run safeguard check");
    assert!(!out.status.success(), "rocket should fail verification");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("SG001"), "expected SG001 in:\n{stderr}");
    assert!(stderr.contains("SG009"), "expected SG009 in:\n{stderr}");
    assert!(
        stderr.contains("verification failed"),
        "stderr was:\n{stderr}"
    );
}

#[test]
fn compile_writes_all_four_artefacts() {
    let dir = fresh_tmp_dir("compile_traffic_light");
    let out = Command::new(BIN)
        .args(["compile", "--no-color", "-o"])
        .arg(&dir)
        .arg(example("traffic_light.sg"))
        .output()
        .expect("run safeguard compile");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    for name in &[
        "safeguard_fsm.h",
        "safeguard_fsm.c",
        "Safeguard.tla",
        "Safeguard.dot",
    ] {
        let path = dir.join(name);
        assert!(
            path.exists(),
            "expected `{}` to exist after compile",
            path.display()
        );
        let body = std::fs::read_to_string(&path).expect("read artefact");
        assert!(!body.is_empty(), "{} is empty", path.display());
    }

    // Quick content cross-checks: each backend's signature lines.
    let header = std::fs::read_to_string(dir.join("safeguard_fsm.h")).unwrap();
    assert!(
        header.contains("SAFEGUARD_FSM_H"),
        "header missing include guard"
    );
    let tla = std::fs::read_to_string(dir.join("Safeguard.tla")).unwrap();
    assert!(tla.starts_with("---- MODULE Safeguard ----"));
    let dot = std::fs::read_to_string(dir.join("Safeguard.dot")).unwrap();
    assert!(dot.starts_with("digraph Safeguard {"));
}

#[test]
fn compile_refuses_to_write_when_verify_fails() {
    let dir = fresh_tmp_dir("compile_rocket");
    let out = Command::new(BIN)
        .args(["compile", "--no-color", "-o"])
        .arg(&dir)
        .arg(example("rocket_abort_system.sg"))
        .output()
        .expect("run safeguard compile");
    assert!(!out.status.success());
    // No partial build: directory should be empty.
    let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert!(
        entries.is_empty(),
        "expected empty output dir on verify failure, found {} entr(ies)",
        entries.len(),
    );
}

#[test]
fn dot_emits_graphviz_to_stdout() {
    let out = Command::new(BIN)
        .args(["dot", "--no-color"])
        .arg(example("traffic_light.sg"))
        .output()
        .expect("run safeguard dot");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("digraph Safeguard {"));
    assert!(stdout.contains("TrafficLight"));
}

#[test]
fn tla_emits_module_to_stdout() {
    let out = Command::new(BIN)
        .args(["tla", "--no-color"])
        .arg(example("autopilot_lane_change.sg"))
        .output()
        .expect("run safeguard tla");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("---- MODULE Safeguard ----"));
    assert!(stdout.trim_end().ends_with("===="));
    // PowerLoss is global in autopilot → must reach Idle action.
    assert!(stdout.contains("LaneChange_Idle_PowerLoss_"));
}

#[test]
fn missing_file_produces_io_error_and_non_zero_exit() {
    let out = Command::new(BIN)
        .args(["check", "--no-color", "/this/path/does/not/exist.sg"])
        .output()
        .expect("run safeguard check");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("reading"),
        "expected I/O context line in: {stderr}"
    );
}

#[test]
fn simulate_runs_a_scenario() {
    let out = Command::new(BIN)
        .arg("simulate")
        .arg(example("autopilot_lane_change.sg"))
        .args(["--events", "DriverRequestLaneChange BlinkerTimeout(600)"])
        .output()
        .expect("run safeguard simulate");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(text.contains("Signalling -> Checking"), "{text}");
    assert!(text.ends_with("Finished in Checking\n"), "{text}");
}

#[test]
fn simulate_strict_fails_when_an_event_is_not_handled() {
    let run = |extra: &[&str]| {
        Command::new(BIN)
            .arg("simulate")
            .arg(example("rocket_abort_system.sg"))
            .args(["--events", "StartCountdown Ignite LiftOff AbortCommand"])
            .args(extra)
            .output()
            .expect("run safeguard simulate")
    };
    assert!(run(&[]).status.success());
    assert_eq!(run(&["--strict"]).status.code(), Some(1));
}

#[test]
fn piped_output_has_no_colour_codes() {
    let out = Command::new(BIN)
        .arg("check")
        .arg(example("rocket_abort_system.sg"))
        .output()
        .expect("run safeguard check");
    assert!(!out.stderr.contains(&0x1b));
}
