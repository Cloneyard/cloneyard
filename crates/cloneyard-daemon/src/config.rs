use std::error::Error as _;
use std::ffi::OsStr;
use std::iter;
use std::path::{Component, Path, PathBuf};
use std::{env, fs, io};

use anyhow::Context as _;
use cloneyard_provider_claude::foreign;
use serde::{Deserialize, Deserializer};
use tracing_subscriber::EnvFilter;

/// The node's settings from `node.toml`.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Runs clones without the sandbox, also on a kernel without Landlock, where they don't start otherwise.
    pub unsandboxed: bool,
    pub sandbox: Sandbox,
    pub log: Log,
    pub telemetry: Telemetry,
    pub retention: Retention,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sandbox {
    /// Paths in `/dev` that clones open besides the ones they always do, such as `/dev/kvm`.
    #[serde(deserialize_with = "devices")]
    pub devices: Vec<PathBuf>,
    /// Paths that clones can't read besides the ones they never do, where `~/` is the home.
    #[serde(deserialize_with = "hidden")]
    pub hidden: Vec<PathBuf>,
    /// Variables that clones get although they are named like a secret, such as `GITHUB_TOKEN`, also without the sandbox.
    #[serde(deserialize_with = "variables")]
    pub env: Vec<String>,
}

fn devices<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PathBuf>, D::Error> {
    let devices = Vec::<PathBuf>::deserialize(deserializer)?;
    for device in &devices {
        let inside = device
            .strip_prefix("/dev")
            .is_ok_and(|rest| rest != Path::new(""));
        if !inside || device.components().any(|part| part == Component::ParentDir) {
            return Err(serde::de::Error::custom(format!(
                "{} is not a path in /dev",
                device.display()
            )));
        }
    }
    Ok(devices)
}

fn hidden<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PathBuf>, D::Error> {
    let home = env::home_dir();
    let mut hidden = Vec::<PathBuf>::deserialize(deserializer)?;
    for path in &mut hidden {
        let full = match (path.strip_prefix("~"), &home) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => path.clone(),
        };
        let problem =
            if !full.is_absolute() || full.components().any(|part| part == Component::ParentDir) {
                "must start with / or ~/ and have no .."
            } else if home.as_ref().is_some_and(|home| home.starts_with(&full)) {
                "holds the whole home, which clones need"
            } else {
                *path = full;
                continue;
            };
        let path = path.display();
        return Err(serde::de::Error::custom(format!("{path} {problem}")));
    }
    Ok(hidden)
}

fn variables<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let names = Vec::<String>::deserialize(deserializer)?;
    if let Some(name) = names.iter().find(|name| foreign(OsStr::new(name))) {
        return Err(serde::de::Error::custom(format!("clones never get {name}")));
    }
    Ok(names)
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Telemetry {
    /// The port on `127.0.0.1` where the daemon receives the telemetry of its clones; 0 takes a free one at each start.
    pub port: u16,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self { port: 7318 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retention {
    /// For how many days the daemon keeps the hook events and telemetry of clones; 0 keeps them for good.
    pub days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self { days: 30 }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    /// A `tracing` filter, such as `info` or `cloneyard_rpc=debug`.
    #[serde(deserialize_with = "filter")]
    pub level: String,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
        }
    }
}

fn filter<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let level = String::deserialize(deserializer)?;
    parse_filter(&level).map_err(serde::de::Error::custom)?;
    Ok(level)
}

// `ParseError` already writes its source into its own message, so `{:#}` would print it twice.
pub(crate) fn parse_filter(directives: &str) -> anyhow::Result<EnvFilter> {
    EnvFilter::try_new(directives).map_err(|error| {
        let causes = iter::successors(
            error.source().and_then(|source| source.source()),
            |&cause| cause.source(),
        );
        let message = iter::once(error.to_string())
            .chain(causes.map(ToString::to_string))
            .collect::<Vec<_>>()
            .join(": ");
        anyhow::anyhow!(message)
    })
}

impl Config {
    /// Reads `path`; a missing file gives the defaults.
    ///
    /// # Errors
    ///
    /// When the file can't be read or has an unknown key or a bad value.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::{env, fs};

    use tempfile::TempDir;

    use super::{Config, Log};

    fn load(text: &str) -> anyhow::Result<Config> {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("node.toml");
        fs::write(&path, text).unwrap();
        Config::load(&path)
    }

    fn error_of(text: &str) -> String {
        format!("{:#}", load(text).unwrap_err())
    }

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let dir = TempDir::new().unwrap();
        let config = Config::load(&dir.path().join("node.toml")).unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.log.level, "info");
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        assert_eq!(load("").unwrap(), Config::default());
    }

    #[test]
    fn reads_the_log_filter() {
        let config = load("[log]\nlevel = \"warn,cloneyard_rpc=debug\"\n").unwrap();
        assert_eq!(
            config.log,
            Log {
                level: "warn,cloneyard_rpc=debug".to_owned()
            }
        );
    }

    #[test]
    fn reads_unsandboxed_and_leaves_it_off_by_default() {
        assert!(load("unsandboxed = true\n").unwrap().unsandboxed);
        assert!(!Config::default().unsandboxed);
    }

    #[test]
    fn reads_the_devices_of_the_sandbox_and_adds_none_by_default() {
        let config = load("[sandbox]\ndevices = [\"/dev/kvm\", \"/dev/dri\"]\n").unwrap();
        assert_eq!(
            config.sandbox.devices,
            [Path::new("/dev/kvm"), Path::new("/dev/dri")]
        );
        assert_eq!(Config::default().sandbox.devices, Vec::<PathBuf>::new());
    }

    #[test]
    fn rejects_a_device_outside_dev_and_all_of_dev() {
        for path in ["/home/me/.ssh", "/dev", "/dev/", "/dev/../etc", "kvm"] {
            let error = error_of(&format!("[sandbox]\ndevices = [\"{path}\"]\n"));
            assert!(error.contains("line 2"), "{error}");
            assert!(
                error.contains(&format!("{path} is not a path in /dev")),
                "{error}"
            );
        }
    }

    #[test]
    fn reads_the_hidden_paths_of_the_sandbox_from_the_home_too_and_adds_none_by_default() {
        let config = load("[sandbox]\nhidden = [\"~/code\", \"/srv/keys\"]\n").unwrap();
        let code = env::home_dir().unwrap().join("code");
        assert_eq!(config.sandbox.hidden, [code, PathBuf::from("/srv/keys")]);
        assert_eq!(Config::default().sandbox.hidden, Vec::<PathBuf>::new());
    }

    #[test]
    fn rejects_a_hidden_path_that_is_not_absolute_or_goes_up() {
        for path in ["code", "~other/code", "~/../other", "/srv/../etc"] {
            let error = error_of(&format!("[sandbox]\nhidden = [\"{path}\"]\n"));
            assert!(error.contains("line 2"), "{error}");
            assert!(
                error.contains(&format!("{path} must start with / or ~/ and have no ..")),
                "{error}"
            );
        }
    }

    #[test]
    fn rejects_a_hidden_path_that_holds_the_whole_home() {
        let home = env::home_dir().unwrap();
        for path in ["/", "~", "~/", home.to_str().unwrap()] {
            let error = error_of(&format!("[sandbox]\nhidden = [\"{path}\"]\n"));
            assert!(error.contains("line 2"), "{error}");
            assert!(
                error.contains(&format!("{path} holds the whole home, which clones need")),
                "{error}"
            );
        }
    }

    #[test]
    fn reads_the_variables_of_the_sandbox_and_adds_none_by_default() {
        let config = load("[sandbox]\nenv = [\"GITHUB_TOKEN\", \"NPM_TOKEN\"]\n").unwrap();
        assert_eq!(config.sandbox.env, ["GITHUB_TOKEN", "NPM_TOKEN"]);
        assert_eq!(Config::default().sandbox.env, Vec::<String>::new());
    }

    #[test]
    fn rejects_a_variable_that_claude_never_inherits() {
        for name in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"] {
            let error = error_of(&format!("[sandbox]\nenv = [\"NPM_TOKEN\", \"{name}\"]\n"));
            assert!(error.contains("line 2"), "{error}");
            assert!(
                error.contains(&format!("clones never get {name}")),
                "{error}"
            );
        }
    }

    #[test]
    fn reads_the_telemetry_port_and_takes_7318_by_default() {
        assert_eq!(load("[telemetry]\nport = 0\n").unwrap().telemetry.port, 0);
        assert_eq!(Config::default().telemetry.port, 7318);
    }

    #[test]
    fn rejects_a_telemetry_port_out_of_range() {
        let error = error_of("[telemetry]\nport = 70000\n");
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn reads_the_days_of_the_retention_and_takes_30_by_default() {
        for days in [0, 90] {
            let config = load(&format!("[retention]\ndays = {days}\n")).unwrap();
            assert_eq!(config.retention.days, days);
        }
        assert_eq!(Config::default().retention.days, 30);
    }

    #[test]
    fn rejects_a_negative_retention() {
        let error = error_of("[retention]\ndays = -1\n");
        assert!(error.contains("node.toml"), "{error}");
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn rejects_an_unknown_key_with_the_path_and_line() {
        let error = error_of("[log]\nlevel = \"info\"\ncolour = \"red\"\n");
        assert!(error.contains("node.toml"), "{error}");
        assert!(error.contains("line 3"), "{error}");
        assert!(error.contains("unknown field `colour`"), "{error}");
    }

    #[test]
    fn rejects_a_bad_log_filter() {
        let error = error_of("[log]\nlevel = \"cloneyard=loud\"\n");
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn rejects_a_bad_field_filter_with_the_regex_error() {
        let error = error_of("[log]\nlevel = \"[{x=/(}]\"\n");
        assert!(
            error.contains(concat!(
                "invalid field filter: error building NFA: error parsing regex: ",
                "regex parse error:\n    /(\n     ^\nerror: unclosed group\n",
            )),
            "{error}"
        );
    }
}
