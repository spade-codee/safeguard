//! `safeguard-web` — the binary that serves the Safeguard dashboard.
//!
//! All compiler logic and route wiring lives in the sibling library
//! crate; this file is thin on purpose. It parses CLI args, binds a
//! TCP listener, and hands control to axum.
//!
//! Defaults are tuned for "open the dashboard on your laptop": bind to
//! `127.0.0.1` rather than `0.0.0.0`, pick port `8080`, and log a
//! single startup line that includes the resolved URL the user can
//! click. The bind address is overridable for the case where the
//! dashboard is fronted by a reverse proxy.

#![forbid(unsafe_code)]

use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tokio::signal;

use safeguard_web::app;

/// CLI shape. Tracks the conventions of `cargo run --bin` so a
/// developer can pass `--port 0` and let the kernel assign one when
/// running multiple instances side by side.
#[derive(Parser, Debug)]
#[command(
    name = "safeguard-web",
    version,
    about = "Web dashboard for the Safeguard compiler"
)]
struct Cli {
    /// Bind address. Defaults to loopback only — change to `0.0.0.0`
    /// when running behind a trusted reverse proxy.
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,

    /// TCP port. Defaults to 8080; pass `0` for an OS-assigned port.
    #[arg(long, default_value_t = 8080)]
    port: u16,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match tokio_main(cli) {
        Ok(()) => ExitCode::from(0),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}

/// Build the tokio runtime explicitly rather than relying on
/// `#[tokio::main]` so the main function's signature stays a regular
/// `fn main() -> ExitCode` — easier to wrap in error handling and
/// easier to read at a glance.
fn tokio_main(cli: Cli) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;
    runtime.block_on(serve(cli))
}

async fn serve(cli: Cli) -> Result<()> {
    let addr = SocketAddr::new(cli.host, cli.port);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    // Re-read the bound address in case the user passed port 0.
    let bound = listener.local_addr().context("reading bound address")?;
    eprintln!("safeguard-web listening on http://{bound}");

    axum::serve(listener, app())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("axum::serve failed")?;
    Ok(())
}

/// Block until SIGINT (or, on Unix, SIGTERM) arrives, then return.
/// axum drains in-flight requests before closing the listener; without
/// this hook a Ctrl-C would tear the runtime down mid-response.
async fn shutdown_signal() {
    let ctrl_c = async {
        // `signal::ctrl_c` only fails if the platform cannot register a
        // handler, which on a developer laptop is effectively never;
        // logging-and-continuing keeps the function panic-free in lib-
        // code style.
        if let Err(e) = signal::ctrl_c().await {
            eprintln!("warning: failed to install Ctrl-C handler: {e}");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        let stream = signal::unix::signal(signal::unix::SignalKind::terminate());
        match stream {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => eprintln!("warning: failed to install SIGTERM handler: {e}"),
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c    => {}
        () = terminate => {}
    }
    eprintln!("safeguard-web: shutdown signal received, draining…");
}
