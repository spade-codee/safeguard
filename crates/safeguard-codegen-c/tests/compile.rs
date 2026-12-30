//! End-to-end test: generate C from a `.sg` source, drop in firmware
//! stubs, and shell out to a real C compiler to prove the output
//! compiles under `-std=c99 -Wall -Wextra -Werror`.
//!
//! The test silently skips when `cc` is not on `$PATH` — CI without a
//! C toolchain still runs the rest of the workspace tests. When `cc`
//! is available (every dev machine, every standard CI image), a
//! regression that breaks generated C is caught here before it ever
//! reaches the dashboard or the CLI.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use safeguard_codegen_c::{render, CFiles};
use safeguard_ir::Ir;
use safeguard_parser::parse;

const TRAFFIC_LIGHT: &str = include_str!("../../../examples/traffic_light.sg");
const AUTOPILOT: &str = include_str!("../../../examples/autopilot_lane_change.sg");

/// User-type header for the traffic_light example — empty, since
/// `pedestrian_waiting` is already `bool`.
const TRAFFIC_LIGHT_USER_TYPES: &str = "/* no user types */\n";

/// Firmware stubs that satisfy every `extern` the generated header
/// declares for traffic_light: one bool sensor, no actuators, the
/// unhandled-event hook, and a `main` that drives a few cycles.
const TRAFFIC_LIGHT_DRIVER: &str = r#"
#include "safeguard_fsm.h"

bool sg_sensor_pedestrian_waiting(void) { return false; }

void safeguard_unhandled_event(
    const char *machine,
    const char *state,
    const char *event)
{
    (void)machine; (void)state; (void)event;
}

int main(void) {
    sg_traffic_light_context_t ctx;
    sg_traffic_light_init(&ctx);
    sg_traffic_light_dispatch(&ctx, SG_TRAFFIC_LIGHT_EVENT_TIMER);
    sg_traffic_light_dispatch(&ctx, SG_TRAFFIC_LIGHT_EVENT_TIMER);
    sg_traffic_light_dispatch(&ctx, SG_TRAFFIC_LIGHT_EVENT_TIMER);
    return 0;
}
"#;

/// Autopilot user types: opaque tokens in Safeguard, concrete typedefs
/// here. This is the file the firmware integrator writes by hand.
const AUTOPILOT_USER_TYPES: &str = r#"
#ifndef SAFEGUARD_USER_TYPES_H
#define SAFEGUARD_USER_TYPES_H
typedef double speed_kph;
typedef double duration_ms;
#endif
"#;

const AUTOPILOT_DRIVER: &str = r#"
#include "safeguard_fsm.h"

bool sg_sensor_blinker_on(void)          { return false; }
speed_kph sg_sensor_speed(void)          { return 0.0; }
bool sg_sensor_blind_spot_clear(void)    { return false; }
bool sg_sensor_gap_sufficient(void)      { return false; }
bool sg_sensor_steering_active(void)     { return false; }
bool sg_sensor_emergency_brake(void)     { return false; }
bool sg_sensor_lane_change_complete(void){ return false; }

void set_blinker(bool on)              { (void)on; }
void engage_steering(void)             {}
void disengage_steering(void)          {}
void alert_driver(const char *msg)     { (void)msg; }

void safeguard_unhandled_event(
    const char *machine,
    const char *state,
    const char *event)
{
    (void)machine; (void)state; (void)event;
}

int main(void) {
    sg_lane_change_context_t ctx;
    sg_lane_change_event_data_t data;
    data.blinker_timeout.duration = 600;
    sg_lane_change_init(&ctx);
    sg_lane_change_dispatch(&ctx, SG_LANE_CHANGE_EVENT_DRIVER_REQUEST_LANE_CHANGE, NULL);
    sg_lane_change_dispatch(&ctx, SG_LANE_CHANGE_EVENT_BLINKER_TIMEOUT, &data);
    sg_lane_change_dispatch(&ctx, SG_LANE_CHANGE_EVENT_GAP_CLEAR, NULL);
    sg_lane_change_dispatch(&ctx, SG_LANE_CHANGE_EVENT_LANE_CHANGE_COMPLETE, NULL);
    sg_lane_change_dispatch(&ctx, SG_LANE_CHANGE_EVENT_POWER_LOSS, NULL);
    return 0;
}
"#;

/// Build a temp dir, write the generated header + source + driver, and
/// invoke `cc -std=c99 -Wall -Wextra -Werror`. Returns the exit
/// status. Skips the test entirely if `cc` is not on `$PATH`.
fn try_compile(name: &str, src: &str, user_types: &str, driver: &str) -> Option<bool> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    // Probe — silently skip if not available.
    if Command::new(&cc).arg("--version").output().is_err() {
        return None;
    }

    let program = parse(src).expect("example must parse");
    let ir = Ir::from_program(&program);
    let CFiles { header, source } = render(&ir);

    let dir: PathBuf = std::env::temp_dir().join(format!("safeguard-c-test-{name}"));
    fs::create_dir_all(&dir).expect("temp dir");
    fs::write(dir.join("safeguard_user_types.h"), user_types).expect("write user types");
    fs::write(dir.join("safeguard_fsm.h"), &header).expect("write header");
    fs::write(dir.join("safeguard_fsm.c"), &source).expect("write source");
    fs::write(dir.join("driver.c"), driver).expect("write driver");

    let status = Command::new(&cc)
        .arg("-std=c99")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-Wno-unused-parameter") // generated stubs leave parameters unused
        .arg("-Wno-empty-translation-unit")
        .arg("-o")
        .arg(dir.join("fsm"))
        .arg(dir.join("driver.c"))
        .arg(dir.join("safeguard_fsm.c"))
        .status()
        .expect("invoke cc");

    Some(status.success())
}

#[test]
fn traffic_light_compiles_clean_under_c99_pedantic() {
    let Some(ok) = try_compile(
        "traffic_light",
        TRAFFIC_LIGHT,
        TRAFFIC_LIGHT_USER_TYPES,
        TRAFFIC_LIGHT_DRIVER,
    ) else {
        eprintln!("`cc` not available — skipping compile test");
        return;
    };
    assert!(ok, "generated traffic_light C did not compile cleanly");
}

#[test]
fn autopilot_compiles_clean_under_c99_pedantic() {
    let Some(ok) = try_compile(
        "autopilot",
        AUTOPILOT,
        AUTOPILOT_USER_TYPES,
        AUTOPILOT_DRIVER,
    ) else {
        eprintln!("`cc` not available — skipping compile test");
        return;
    };
    assert!(ok, "generated autopilot C did not compile cleanly");
}
