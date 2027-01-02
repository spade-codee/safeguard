# Changelog

Versions follow [Semantic Versioning](https://semver.org).

## [2.0.0] - Unreleased

The first release with ready-to-run downloads. Version 1.0.0 was only ever
available as source code.

### Breaking changes

- **C output:** if a machine's events carry parameters, its `dispatch`
  function takes a third argument with the event data. Pass `NULL` for
  events that have none. Other machines are unchanged.
- **Stricter checks:** some programs that used to pass `safeguard check` are
  now rejected. See SG010 to SG013 below.
- Building from source needs Rust 1.85. The README said 1.74, which had
  already stopped working.

### Added

- `safeguard simulate` runs a machine step by step, typed live or from a
  scenario. `--strict` turns a scenario into a test.
- A live simulator in the web dashboard. It also runs programs that fail
  verification, so you can watch them go wrong.
- SG001 and SG009 print the shortest event sequence that leads to the problem.
- New checks: undeclared names (SG010), duplicate names (SG011), handlers
  hidden behind an earlier one (SG012) and mismatched event parameters (SG013).
- Number sensors in the TLA+ output. A guard such as `speed > 5` was left out
  of the spec before.

### Fixed

- **The TLA+ output could hide real failures.** For a guard such as
  `a || speed > 5` the spec kept only `a`, so TLC could report no error for a
  machine that reaches a bad state. If you checked a design with TLC before,
  regenerate the spec and run it again.
- **The C output ignored conditions on event parameters.** A transition with
  `where duration >= 500` fired whatever the duration was.
- Very long or deeply nested guards crashed the compiler. They now give a
  normal error.
- Output sent to a file or another program no longer contains colour codes.

### Security

- Updated `serde_json`, which the web dashboard uses, to fix three published
  vulnerabilities.

[2.0.0]: https://github.com/spade-codee/safeguard/releases/tag/v2.0.0
