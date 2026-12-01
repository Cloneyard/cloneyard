//! How the daemon starts the holders of interactive clones: each in a systemd user scope of its own when the user manager answers, so stopping the daemon doesn't stop it, and otherwise only in a session of its own.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use cloneyard_api::clone::Handle;
use ulid::Ulid;

/// Where the daemon starts its holders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Holders {
    /// Each in a systemd user scope of its own, through `systemd-run`.
    InScopes,
    /// Only in a session of their own, as `systemd-run --user --scope` fails with this reason.
    InSessions { reason: String },
}

impl Holders {
    /// Whether `systemd-run --user --scope` starts a program here.
    pub(crate) async fn find() -> Self {
        let output = tokio::process::Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await;
        match output {
            Ok(output) if output.status.success() => Self::InScopes,
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let reason = stderr
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map_or_else(|| output.status.to_string(), ToOwned::to_owned);
                Self::InSessions { reason }
            }
            Err(error) => Self::InSessions {
                reason: format!("cannot run systemd-run: {error}"),
            },
        }
    }

    /// `holder` as this says to start it for the clone with `handle`: in a new scope, or as it is.
    pub(crate) fn start(&self, handle: Handle, holder: Command) -> Command {
        match self {
            Self::InScopes => in_scope(handle, Ulid::generate(), &holder),
            Self::InSessions { .. } => holder,
        }
    }
}

/// The daemon's own binary as this process started it, which stays the same when a newer one replaces it on disk.
pub(crate) fn daemon_binary() -> PathBuf {
    PathBuf::from(format!("/proc/{}/exe", std::process::id()))
}

/// `systemd-run --user --scope` of `holder` in the unit `cloneyard-<handle>-<start>`, a new one for each start, as the scope of the last start may still be loaded.
fn in_scope(handle: Handle, start: Ulid, holder: &Command) -> Command {
    let mut scoped = Command::new("systemd-run");
    scoped
        .args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!(
            "--unit=cloneyard-{}-{}",
            handle.to_string().to_lowercase(),
            start.to_string().to_lowercase()
        ))
        .arg(format!("--description=Cloneyard holder of {handle}"))
        .arg("--")
        .arg(holder.get_program())
        .args(holder.get_args());
    for (name, value) in holder.get_envs() {
        match value {
            Some(value) => scoped.env(name, value),
            None => scoped.env_remove(name),
        };
    }
    if let Some(dir) = holder.get_current_dir() {
        scoped.current_dir(dir);
    }
    scoped
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;
    use std::process::Command;

    use cloneyard_api::clone::Handle;
    use ulid::Ulid;

    use super::{Holders, daemon_binary, in_scope};

    #[test]
    fn a_holder_in_a_scope_runs_the_daemons_binary_in_a_unit_of_its_handle_and_start() {
        let mut holder = Command::new(daemon_binary());
        holder
            .args(["holder", "--socket", "/run/cloneyard/holders/CT-0002.sock"])
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .current_dir("/data/clones/x/checkout");
        let start = Ulid::from_string("01KB6Z0000000000000000ABCD").unwrap();

        let scoped = in_scope(Handle::new(2), start, &holder);

        let args: Vec<&OsStr> = scoped.get_args().collect();
        let envs: Vec<(&OsStr, Option<&OsStr>)> = scoped.get_envs().collect();
        let daemon = format!("/proc/{}/exe", std::process::id());
        assert_eq!(scoped.get_program(), "systemd-run");
        assert_eq!(
            args,
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--unit=cloneyard-ct-0002-01kb6z0000000000000000abcd",
                "--description=Cloneyard holder of CT-0002",
                "--",
                daemon.as_str(),
                "holder",
                "--socket",
                "/run/cloneyard/holders/CT-0002.sock"
            ]
        );
        assert_eq!(
            envs,
            [
                (OsStr::new("TERM"), Some(OsStr::new("xterm-256color"))),
                (OsStr::new("TMUX"), None)
            ]
        );
        assert_eq!(
            scoped.get_current_dir(),
            Some(Path::new("/data/clones/x/checkout"))
        );
    }

    #[test]
    fn a_holder_in_a_session_starts_as_it_is() {
        let holders = Holders::InSessions {
            reason: "Failed to connect to bus: No such file or directory".to_owned(),
        };

        let started = holders.start(Handle::new(2), Command::new(daemon_binary()));

        assert_eq!(started.get_program(), daemon_binary());
        assert_eq!(started.get_args().count(), 0);
    }
}
