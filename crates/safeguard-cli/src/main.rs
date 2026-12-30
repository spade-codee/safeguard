//! The `safeguard` compiler driver.
//!
//! `safeguard` is a single binary that ties together the four library
//! crates a Safeguard pipeline depends on — parser → IR → verifier →
//! code generators (C99, TLA+, DOT). Each subcommand corresponds to a
//! distinct point in that pipeline:
//!
//! - `check <file>` — parse + verify; no artefacts; exits `1` on errors.
//! - `compile <file> [-o]` — full pipeline; writes `safeguard_fsm.{h,c}`,
//!   `Safeguard.tla`, and `Safeguard.dot` to the output directory
//!   (defaults to `./out`).
//! - `simulate <file> [--events]` — run a machine step by step, from a
//!   scenario or interactively.
//! - `dot <file> [-o]` — just the Graphviz DOT diagram. Stdout by default.
//! - `tla <file> [-o]` — just the TLA+ module. Stdout by default.
//!
//! ## Diagnostics
//!
//! Parser and verifier errors are rendered with `codespan-reporting`
//! exactly the way `rustc` renders its own — severity tag, code, source
//! excerpt, underlined span, and (for SG001) a diff-style fix
//! suggestion. The CLI does not roll its own renderer; it delegates to
//! `safeguard_types::render_ansi` (or its non-color counterpart) so the
//! dashboard, the CLI, and any future LSP integration all show the same
//! shape of diagnostic.
//!
//! ## Exit codes
//!
//! | Code | Meaning                                                     |
//! | ---- | ----------------------------------------------------------- |
//! | 0    | Success                                                     |
//! | 1    | Parse or verify error, or I/O failure                       |
//! | 2    | Usage error (handled automatically by `clap`)               |
//!
//! Warnings — the verifier currently emits none, but the diagnostic
//! infrastructure supports them — do **not** cause a non-zero exit.
//! That follows the `rustc` convention: warnings inform, errors stop.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use codespan_reporting::diagnostic::{Diagnostic as CDiag, Label as CLabel};
use codespan_reporting::files::SimpleFiles;
use codespan_reporting::term::{
    self,
    termcolor::{Ansi, NoColor},
    Config,
};
use colored::Colorize;

use safeguard_codegen_c::{render as render_c, CFiles};
use safeguard_codegen_dot::render as render_dot;
use safeguard_codegen_tlaplus::render as render_tla;
use safeguard_ir::Ir;
use safeguard_parser::{parse, ParseError};
use safeguard_sim::{Command, Outcome, Simulator};
use safeguard_types::{
    has_errors, render as render_diags_plain, render_ansi as render_diags_ansi, verify, Diagnostic,
    Severity,
};

/// Top-level CLI shape. `clap` derives the argument parser from this.
#[derive(Parser, Debug)]
#[command(
    name    = "safeguard",
    version,
    about   = "A safety-critical finite state machine compiler.",
    long_about = None,
)]
struct Cli {
    /// Disable ANSI color output. By default, color is enabled when
    /// stdout is a terminal and disabled when it is piped or
    /// redirected, matching the convention of `rustc` and `cargo`.
    #[arg(long, global = true)]
    no_color: bool,

    #[command(subcommand)]
    command: Commands,
}

/// Subcommand enumeration. One variant per pipeline endpoint.
#[derive(Subcommand, Debug)]
enum Commands {
    /// Parse and verify a Safeguard program. No code is generated.
    Check {
        /// Path to a `.sg` source file.
        file: PathBuf,
    },

    /// Compile a Safeguard program to C, TLA+, and DOT artefacts.
    ///
    /// On verification errors, no artefacts are written — a partial
    /// build is worse than no build at all for a downstream firmware
    /// integrator who might pick up the C file by mistake.
    Compile {
        /// Path to a `.sg` source file.
        file: PathBuf,
        /// Output directory. Created if it does not exist.
        #[arg(short, long, default_value = "out")]
        out: PathBuf,
    },

    /// Run a state machine step by step.
    ///
    /// Give a scenario with `--events`, or leave it out to type commands.
    /// A command is `Event`, `Event(value)` or `sensor=value`. Programs
    /// that fail verification can be run too, to see how they go wrong.
    Simulate {
        /// Path to a `.sg` source file.
        file: PathBuf,
        /// Scenario, e.g. "speed=80 Start BlinkerTimeout(600)".
        #[arg(short, long)]
        events: Option<String>,
        /// Which machine to run. Defaults to the first in the file.
        #[arg(short, long)]
        machine: Option<String>,
        /// Exit with an error if any event reaches the fault hook, so a
        /// scenario can be used as a test.
        #[arg(long)]
        strict: bool,
    },

    /// Render the program's state diagram as Graphviz DOT.
    ///
    /// This subcommand is total — even a program with verification
    /// errors produces valid DOT. That is intentional: a diagram of a
    /// broken program is often how the developer notices the breakage.
    Dot {
        /// Path to a `.sg` source file.
        file: PathBuf,
        /// Output path. Writes to stdout when omitted.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// Render the program as a TLA+ module.
    ///
    /// As with `dot`, TLA+ rendering is total — a buggy spec is still
    /// worth feeding to TLC, which may surface the same bug as a
    /// counterexample trace.
    Tla {
        /// Path to a `.sg` source file.
        file: PathBuf,
        /// Output path. Writes to stdout when omitted.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if !use_color(&cli) {
        colored::control::set_override(false);
    }
    match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            // `anyhow::Error` formats its full chain with `{:#}`, which
            // captures `with_context(...)` annotations.
            eprintln!("{} {e:#}", "error:".red().bold());
            ExitCode::from(1)
        }
    }
}

/// Dispatch on the parsed subcommand. Splitting `run` from `main` lets
/// the top-level `?` propagate a single `anyhow::Result` for all
/// I/O-style failures while every subcommand returns an `ExitCode` for
/// the *successful-but-non-zero* cases (verify failed, parse failed).
fn run(cli: &Cli) -> Result<ExitCode> {
    let color = use_color(cli);
    match &cli.command {
        Commands::Check { file } => cmd_check(file, color),
        Commands::Compile { file, out } => cmd_compile(file, out, color),
        Commands::Simulate {
            file,
            events,
            machine,
            strict,
        } => cmd_simulate(file, events.as_deref(), machine.as_deref(), *strict, color),
        Commands::Dot { file, out } => cmd_dot(file, out.as_deref(), color),
        Commands::Tla { file, out } => cmd_tla(file, out.as_deref(), color),
    }
}

/// Colour is for people: on only when both outputs are terminals, and never
/// with `--no-color` or the `NO_COLOR` convention.
fn use_color(cli: &Cli) -> bool {
    !cli.no_color
        && std::env::var_os("NO_COLOR").is_none()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
}

// ─── Subcommand implementations ──────────────────────────────────────

fn cmd_check(file: &Path, color: bool) -> Result<ExitCode> {
    let source = read_source(file)?;
    let display_name = file.display().to_string();

    let program = match parse(&source) {
        Ok(p) => p,
        Err(errs) => {
            emit_parse_errors(&errs, &display_name, &source, color);
            eprintln!(
                "{} parse failed ({})",
                "error:".red().bold(),
                error_count(errs.len())
            );
            return Ok(ExitCode::from(1));
        }
    };
    let ir = Ir::from_program(&program);
    let diags = verify(&ir);
    print_diagnostics(&diags, &display_name, &source, color);

    if has_errors(&diags) {
        let n = diags
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error))
            .count();
        eprintln!(
            "{} verification failed ({})",
            "error:".red().bold(),
            error_count(n),
        );
        Ok(ExitCode::from(1))
    } else {
        eprintln!("{} {display_name}", "ok".green().bold());
        Ok(ExitCode::from(0))
    }
}

fn cmd_compile(file: &Path, out_dir: &Path, color: bool) -> Result<ExitCode> {
    let source = read_source(file)?;
    let display_name = file.display().to_string();

    let program = match parse(&source) {
        Ok(p) => p,
        Err(errs) => {
            emit_parse_errors(&errs, &display_name, &source, color);
            eprintln!(
                "{} parse failed ({})",
                "error:".red().bold(),
                error_count(errs.len())
            );
            return Ok(ExitCode::from(1));
        }
    };
    let ir = Ir::from_program(&program);
    let diags = verify(&ir);
    print_diagnostics(&diags, &display_name, &source, color);

    if has_errors(&diags) {
        let n = diags
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error))
            .count();
        eprintln!(
            "{} aborting: {} (no artefacts written)",
            "error:".red().bold(),
            error_count(n),
        );
        return Ok(ExitCode::from(1));
    }

    let CFiles {
        header,
        source: c_src,
    } = render_c(&ir);
    let tla = render_tla(&ir);
    let dot = render_dot(&ir);

    fs::create_dir_all(out_dir)
        .with_context(|| format!("creating output directory `{}`", out_dir.display()))?;

    let outputs: [(&str, &str); 4] = [
        ("safeguard_fsm.h", &header),
        ("safeguard_fsm.c", &c_src),
        ("Safeguard.tla", &tla),
        ("Safeguard.dot", &dot),
    ];

    eprintln!(
        "{} {display_name} -> {}/",
        "compiled".green().bold(),
        out_dir.display(),
    );
    for (name, content) in &outputs {
        let path = out_dir.join(name);
        fs::write(&path, content).with_context(|| format!("writing `{}`", path.display()))?;
        eprintln!("  {name:<20} {}", format_size(content.len()));
    }
    Ok(ExitCode::from(0))
}

fn cmd_simulate(
    file: &Path,
    events: Option<&str>,
    machine: Option<&str>,
    strict: bool,
    color: bool,
) -> Result<ExitCode> {
    let source = read_source(file)?;
    let display_name = file.display().to_string();
    let program = match parse(&source) {
        Ok(p) => p,
        Err(errs) => {
            emit_parse_errors(&errs, &display_name, &source, color);
            return Ok(ExitCode::from(1));
        }
    };
    let ir = Ir::from_program(&program);
    if has_errors(&verify(&ir)) {
        eprintln!(
            "{} this program fails verification; run `safeguard check` for details",
            "warning:".yellow().bold()
        );
    }
    let mut sim = Simulator::new(&ir, machine)?;
    println!("{} starts in {}", sim.machine().bold(), sim.state().green());
    for call in sim.initial_calls() {
        println!("      {call}");
    }

    let mut faults = 0;
    if let Some(script) = events {
        for command in Command::parse_script(script)? {
            faults += usize::from(simulate_one(&mut sim, &command)?);
        }
    } else {
        let interactive = io::stdin().is_terminal();
        if interactive {
            let known: Vec<&str> = ir
                .machines
                .iter()
                .filter(|m| m.name.value == sim.machine())
                .flat_map(|m| m.events.iter().map(String::as_str))
                .collect();
            println!("Events: {}", known.join(", "));
            println!("Set a sensor with name=value. Ctrl-D to finish.");
        }
        for line in io::stdin().lock().lines() {
            let line = line.context("reading commands")?;
            for command in Command::parse_script(&line)? {
                match simulate_one(&mut sim, &command) {
                    Ok(fault) => faults += usize::from(fault),
                    // A typo should not end an interactive session.
                    Err(e) if interactive => eprintln!("{} {e}", "error:".red().bold()),
                    Err(e) => return Err(e),
                }
            }
            io::stdout().flush().context("writing output")?;
        }
    }
    println!("Finished in {}", sim.state().green());
    if strict && faults > 0 {
        eprintln!(
            "{} {faults} event{} reached the fault hook",
            "error:".red().bold(),
            if faults == 1 { "" } else { "s" }
        );
        return Ok(ExitCode::from(1));
    }
    Ok(ExitCode::from(0))
}

/// Run and print one command. Returns whether it reached the fault hook.
fn simulate_one(sim: &mut Simulator<'_>, command: &Command) -> Result<bool> {
    let before = sim.broken_requirements();
    let step = sim.run(command)?;
    match (&step, command) {
        (Some(step), _) => {
            let what = match step.outcome {
                Outcome::Moved => format!("{} -> {}", step.from, step.to.green()),
                Outcome::Ignored => format!("ignored in {} (marked unhandled)", step.from),
                Outcome::GuardsFailed => {
                    format!("{} no guard passed in {}", "fault:".red().bold(), step.from)
                }
                Outcome::NoHandler => {
                    format!("{} no handler in {}", "fault:".red().bold(), step.from)
                }
            };
            println!("  {:<28} {what}", step.event);
            for call in &step.calls {
                println!("      {call}");
            }
        }
        (None, Command::Set { sensor, value }) => println!("  {sensor} = {value}"),
        (None, Command::Send { .. }) => {}
    }
    let moved = step.as_ref().is_some_and(|s| s.outcome == Outcome::Moved);
    for problem in sim.broken_requirements() {
        if moved || !before.contains(&problem) {
            println!(
                "      {} outside what {} requires: {problem}",
                "note:".yellow(),
                sim.state()
            );
        }
    }
    Ok(step.is_some_and(|s| s.outcome.is_fault()))
}

fn cmd_dot(file: &Path, out: Option<&Path>, color: bool) -> Result<ExitCode> {
    let source = read_source(file)?;
    let display_name = file.display().to_string();

    let program = match parse(&source) {
        Ok(p) => p,
        Err(errs) => {
            emit_parse_errors(&errs, &display_name, &source, color);
            return Ok(ExitCode::from(1));
        }
    };
    let ir = Ir::from_program(&program);
    write_or_stdout(out, &render_dot(&ir))?;
    Ok(ExitCode::from(0))
}

fn cmd_tla(file: &Path, out: Option<&Path>, color: bool) -> Result<ExitCode> {
    let source = read_source(file)?;
    let display_name = file.display().to_string();

    let program = match parse(&source) {
        Ok(p) => p,
        Err(errs) => {
            emit_parse_errors(&errs, &display_name, &source, color);
            return Ok(ExitCode::from(1));
        }
    };
    let ir = Ir::from_program(&program);
    write_or_stdout(out, &render_tla(&ir))?;
    Ok(ExitCode::from(0))
}

// ─── I/O helpers ─────────────────────────────────────────────────────

fn read_source(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading `{}`", path.display()))
}

fn write_or_stdout(out: Option<&Path>, content: &str) -> Result<()> {
    match out {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("creating `{}`", parent.display()))?;
                }
            }
            fs::write(path, content).with_context(|| format!("writing `{}`", path.display()))
        }
        None => {
            print!("{content}");
            Ok(())
        }
    }
}

// ─── Diagnostic rendering ────────────────────────────────────────────

fn print_diagnostics(diags: &[Diagnostic], source_name: &str, source: &str, color: bool) {
    if diags.is_empty() {
        return;
    }
    let rendered = if color {
        render_diags_ansi(diags, source_name, source)
    } else {
        render_diags_plain(diags, source_name, source)
    };
    eprint!("{rendered}");
}

/// Render parser errors directly via `codespan-reporting`. The parser
/// owns a richer `ParseError` enum than the verifier — there is no
/// shared `Diagnostic` type — so we build the codespan diagnostics
/// inline rather than threading them through the verifier renderer.
fn emit_parse_errors(errs: &[ParseError], source_name: &str, source: &str, color: bool) {
    let mut files = SimpleFiles::new();
    let file_id = files.add(source_name.to_string(), source.to_string());
    let config = Config::default();

    let cdiags: Vec<CDiag<usize>> = errs
        .iter()
        .map(|e| {
            CDiag::error()
                .with_message(e.to_string())
                .with_labels(vec![CLabel::primary(file_id, e.span().clone())])
        })
        .collect();

    if color {
        let mut buf: Ansi<Vec<u8>> = Ansi::new(Vec::new());
        for d in &cdiags {
            let _ = term::emit(&mut buf, &config, &files, d);
        }
        eprint!("{}", String::from_utf8_lossy(&buf.into_inner()));
    } else {
        let mut buf: NoColor<Vec<u8>> = NoColor::new(Vec::new());
        for d in &cdiags {
            let _ = term::emit(&mut buf, &config, &files, d);
        }
        eprint!("{}", String::from_utf8_lossy(&buf.into_inner()));
    }
}

// ─── Small formatting helpers ────────────────────────────────────────

/// `"3 errors"` or `"1 error"`.
fn error_count(n: usize) -> String {
    if n == 1 {
        "1 error".to_string()
    } else {
        format!("{n} errors")
    }
}

/// Compact byte-size string for the build summary line.
fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
