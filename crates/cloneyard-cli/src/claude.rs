use std::path::Path;

use anyhow::Context as _;
use cloneyard_provider_claude::command;
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};

/// Runs `claude auth login` on this terminal with `dir` as its config directory, and tells whether `dir` holds a login afterwards.
pub(crate) fn log_in(dir: &Path) -> anyhow::Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    runtime.block_on(async {
        // Ctrl+C reaches claude as well; with a handler in place, cy outlives it and cleans up.
        let _interrupt = signal(SignalKind::interrupt()).context("cannot handle SIGINT")?;
        command(dir)
            .args(["auth", "login"])
            .status()
            .await
            .context("cannot run claude")?;
        let status = command(dir)
            .args(["auth", "status", "--json"])
            .output()
            .await
            .context("cannot run claude")?;
        let status: Value = serde_json::from_slice(&status.stdout).with_context(|| {
            format!(
                "invalid output of claude auth status: {}",
                String::from_utf8_lossy(&status.stderr).trim_end()
            )
        })?;
        Ok(status.get("loggedIn").and_then(Value::as_bool) == Some(true))
    })
}
