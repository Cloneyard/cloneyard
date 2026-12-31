use std::env;
use std::ffi::OsStr;
use std::future::Future;
use std::io::{self, IsTerminal as _};

use anyhow::Context as _;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

use crate::config::parse_filter;
use crate::{Config, Daemon, Log, Sandboxing, environment, paths};

/// Runs the daemon in the foreground until SIGTERM or SIGINT.
///
/// # Errors
///
/// When the settings are invalid or the daemon can't start, for example because another one runs.
pub fn run() -> anyhow::Result<()> {
    let config_file = paths::config_file()?;
    let config = Config::load(&config_file)?;
    init_logging(&config.log)?;
    let allowed_secrets = config.sandbox.env.clone();
    let sandboxing = Sandboxing::new(config.unsandboxed, config.sandbox, &config_file);
    match &sandboxing {
        Sandboxing::On { hidden, .. } => {
            for path in hidden.iter().filter(|path| !path.exists()) {
                tracing::warn!(
                    "cannot find {}, which {} hides from clones",
                    path.display(),
                    config_file.display()
                );
            }
        }
        Sandboxing::Off => tracing::warn!(
            "clones run without the sandbox, as {} says unsandboxed = true",
            config_file.display()
        ),
        Sandboxing::Unavailable { .. } => tracing::warn!(
            "this kernel has no Landlock, so clones won't start unless {} says unsandboxed = true",
            config_file.display()
        ),
    }
    let withheld = environment::withheld(&allowed_secrets);
    if !withheld.is_empty() {
        tracing::info!(
            "clones don't get {}, which are named like secrets, unless env under [sandbox] in {} names them",
            withheld.join(OsStr::new(", ")).display(),
            config_file.display()
        );
    }
    let runtime_dir = paths::runtime_dir()?;
    let data_dir = paths::data_dir()?;
    tokio::runtime::Runtime::new()
        .context("cannot start the tokio runtime")?
        .block_on(async {
            let shutdown = shutdown_signal()?;
            let daemon = Daemon::bind(
                &runtime_dir,
                &data_dir,
                sandboxing,
                allowed_secrets,
                config.telemetry.port,
                config.retention,
            )
            .await?;
            daemon.serve(shutdown).await
        })
}

fn init_logging(log: &Log) -> anyhow::Result<()> {
    let filter = match env::var_os(EnvFilter::DEFAULT_ENV).filter(|value| !value.is_empty()) {
        Some(directives) => parse_filter(&directives.to_string_lossy())
            .with_context(|| format!("invalid {}", EnvFilter::DEFAULT_ENV))?,
        None => parse_filter(&log.level)?,
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .init();
    Ok(())
}

fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => tracing::info!("SIGTERM received"),
            _ = interrupt.recv() => tracing::info!("SIGINT received"),
        }
    })
}
