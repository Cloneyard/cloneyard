// Each test crate uses only some of these helpers.
#![allow(dead_code)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};
use tempfile::TempDir;

pub struct Node {
    pub home: TempDir,
}

/// The `node.toml` of a test node, whose daemon takes a free telemetry port, as tests run side by side.
pub const NODE_TOML: &str = "[telemetry]\nport = 0\n";

/// The section on decisions, of 103 tokens, in the briefing for a project with one repo and no decision.
pub const NO_DECISIONS: &str = "# Decisions\n\
    \n\
    When your user says how something is to be done from now on, not only in this task, \
    such as a format, a convention or one of two ways to do a thing, \
    run `cy decision add \"<one sentence that stands on its own>\"`, as a command by itself, \
    before you end your turn, so that later clones keep to it. \
    It holds once your user accepts it. \
    Don't record what only this task needs or what you chose yourself.\n";

impl Node {
    pub fn new() -> Self {
        let node = Self {
            // A clone writes in /tmp, so a repo there couldn't be hidden from it.
            home: TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
        };
        let config = node.home.path().join("config").join("cloneyard");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("node.toml"), NODE_TOML).unwrap();
        node
    }

    pub fn cy(&self, subcommand: &str) -> Command {
        let home = self.home.path();
        let mut cy = Command::new(env!("CARGO_BIN_EXE_cy"));
        cy.arg(subcommand)
            .env_clear()
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_RUNTIME_DIR", home)
            // The home is in this repo's target dir, and git would find this repo above it.
            .env("GIT_CEILING_DIRECTORIES", env!("CARGO_TARGET_TMPDIR"));
        if let Some(path) = env::var_os("PATH") {
            cy.env("PATH", path);
        }
        cy
    }

    pub fn socket(&self) -> PathBuf {
        self.home.path().join("cloneyard").join("daemon.sock")
    }

    /// Where `cy` keeps its working files.
    pub fn work(&self) -> PathBuf {
        self.home.path().join("data/cloneyard/work")
    }

    pub fn start_daemon(&self) -> Daemon {
        self.spawn(self.cy("daemon"))
    }

    pub fn spawn(&self, mut daemon: Command) -> Daemon {
        let child = daemon
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon(child);
        wait_until("the daemon to listen", || {
            UnixStream::connect(self.socket()).is_ok()
        });
        daemon
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // Holders outlive their daemon, so what the node records as running ends with the test.
        let records = self.home.path().join("cloneyard/processes");
        let Ok(entries) = fs::read_dir(records) else {
            return;
        };
        let running: Vec<(i32, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let record = fs::read_to_string(entry.path()).ok()?;
                let (pid, started) = record.trim_end().split_once(' ')?;
                Some((pid.parse().ok()?, started.to_owned()))
            })
            .filter(|(pid, started)| started_at(*pid).as_ref() == Some(started))
            .collect();
        for signal in [Signal::TERM, Signal::KILL] {
            for (pid, _) in &running {
                if let Some(group) = Pid::from_raw(*pid) {
                    let _ = kill_process_group(group, signal);
                }
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && running
                    .iter()
                    .any(|(pid, started)| started_at(*pid).as_ref() == Some(started))
            {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// The start time of process `pid`, as `/proc/<pid>/stat` gives it, while it runs and isn't a zombie.
fn started_at(pid: i32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    fields.nth(18).map(ToOwned::to_owned)
}

/// Kills the daemon when a test fails before it stops.
pub struct Daemon(pub Child);

impl Daemon {
    pub fn terminate(mut self) -> ExitStatus {
        let pid = self.0.id().to_string();
        let kill = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        assert!(kill.success());
        let mut status = None;
        wait_until("the daemon to exit", || {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // A killed daemon leaves the holders of its interactive clones running, so SIGTERM goes first.
        if let Ok(None) = self.0.try_wait() {
            let pid = self.0.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && matches!(self.0.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

pub fn stderr_of_failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8(output.stderr.clone()).unwrap()
}

pub fn stdout_of_success(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// A new git repo at `path`, given as its canonical path.
pub fn repo(path: &Path) -> PathBuf {
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
    fs::canonicalize(path).unwrap()
}

/// Commits `files` to a new repo at `path`, with no config but the repo's own.
pub fn committed_repo(path: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(path).unwrap();
    for (file, content) in files {
        let file = path.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["add", "--all"],
        &["commit", "--quiet", "--allow-empty", "-m", "first"],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", "2026-11-05T10:00:00Z")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

/// Gives the repo at `path` its `origin` at `url`.
pub fn set_origin(path: &Path, url: &str) {
    let status = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["remote", "add", "origin", url])
        .status()
        .unwrap();
    assert!(status.success());
}

/// Adds project `crm` with repos `crm-backend` and `crm-frontend` in `code/`, which have remotes.
pub fn add_crm(node: &Node) -> (PathBuf, PathBuf) {
    let code = node.home.path().join("code");
    let backend = repo(&code.join("crm-backend"));
    set_origin(&backend, "git@gitlab.example.com:crm/backend.git");
    let frontend = repo(&code.join("crm-frontend"));
    set_origin(&frontend, "https://gitlab.example.com/crm/frontend.git");
    stdout_of_success(&node.cy("project").args(["add", "crm"]).output().unwrap());
    for path in ["crm-backend", "./crm-frontend"] {
        let output = node
            .cy("repo")
            .args(["add", "crm", path])
            .current_dir(&code)
            .output()
            .unwrap();
        let stdout = stdout_of_success(&output);
        let name = path.trim_start_matches("./");
        assert!(
            stdout.starts_with(&format!("added repo {name} to project crm (")),
            "{stdout:?}"
        );
    }
    (backend, frontend)
}

pub fn project_add(node: &Node, path: &Path) -> Output {
    node.cy("project").arg("add").arg(path).output().unwrap()
}

pub const LOG_IN: &str = r#"echo '{"accessToken": "test"}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
echo '{"numStartups": 0}' > "$CLAUDE_CONFIG_DIR/.claude.json""#;

/// A login of the Claude account `email` whose credentials are `token`.
pub fn log_in_as(email: &str, token: &str) -> String {
    format!(
        r#"echo '{token}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
echo '{{"oauthAccount": {{"accountUuid": "{email}", "organizationUuid": "o1", "emailAddress": "{email}", "organizationName": "Acme"}}}}' > "$CLAUDE_CONFIG_DIR/.claude.json""#
    )
}

pub const STATUS: &str = r#"if [ -f "$CLAUDE_CONFIG_DIR/.credentials.json" ]; then
    echo '{"loggedIn": true}'
else
    echo '{"loggedIn": false}'
    exit 1
fi"#;

/// Puts a `claude` in `bin/` whose `auth login` runs `login` and whose `auth status` reports a login when `.credentials.json` is in `$CLAUDE_CONFIG_DIR`.
pub fn fake_claude(node: &Node, login: &str) {
    fake_claude_with_status(node, login, STATUS);
}

pub fn fake_claude_with_status(node: &Node, login: &str, status: &str) {
    let bin = node.home.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    fs::write(
        &claude,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
"auth login")
{login}
;;
"auth status")
{status}
;;
*)
exit 2
;;
esac
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `bin/` in the node's home, where the fake `claude` is, before the inherited `PATH`.
pub fn bin_path(node: &Node) -> OsString {
    let mut path = OsString::from(node.home.path().join("bin"));
    if let Some(inherited) = env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    path
}

/// `cy account add <name>`, which finds the fake `claude` first on its `PATH`.
pub fn account_add(node: &Node, name: &str) -> Command {
    let mut cy = node.cy("account");
    cy.args(["add", name]).env("PATH", bin_path(node));
    cy
}

/// `cy account login <name>`, which finds the fake `claude` first on its `PATH`.
pub fn account_login(node: &Node, name: &str) -> Command {
    let mut cy = node.cy("account");
    cy.args(["login", name]).env("PATH", bin_path(node));
    cy
}

pub fn accounts_dir(node: &Node) -> PathBuf {
    node.home.path().join("data/cloneyard/accounts")
}

/// The directory of account `name`, as the daemon records it.
pub fn claude_dir(node: &Node, name: &str) -> PathBuf {
    fs::canonicalize(accounts_dir(node))
        .unwrap()
        .join(name)
        .join("claude")
}
