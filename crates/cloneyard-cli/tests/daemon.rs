use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::{
    Daemon, LOG_IN, NODE_TOML, Node, account_add, account_login, accounts_dir, add_crm, claude_dir,
    fake_claude, fake_claude_with_status, log_in_as, project_add, repo, set_origin,
    stderr_of_failure, stdout_of_success, wait_until,
};

mod common;

const SCHEMA: &str = include_str!("../../../schema/cloneyard.openrpc.json");

/// The node id in `cloneyard <version>, node <id>, round trip <ms> ms`.
fn node_id_from_ping(node: &Node) -> String {
    let output = node.cy("ping").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let prefix = concat!("cloneyard ", env!("CARGO_PKG_VERSION"), ", node ");
    let parsed = stdout.strip_prefix(prefix).and_then(|rest| {
        let (node_id, round_trip) = rest.split_once(", round trip ")?;
        let milliseconds = round_trip.strip_suffix(" ms\n")?;
        milliseconds.parse::<f64>().ok()?;
        Some(node_id.to_owned())
    });
    parsed.unwrap_or_else(|| panic!("unexpected output: {stdout:?}"))
}

#[test]
fn ping_prints_the_daemon_version_node_id_and_round_trip() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let node_id = node_id_from_ping(&node);

    assert_eq!(node_id.len(), 26, "{node_id}");
    assert!(
        node_id.chars().all(|c| c.is_ascii_alphanumeric()),
        "{node_id}"
    );
}

#[test]
fn the_node_id_survives_a_restart() {
    let node = Node::new();
    let daemon = node.start_daemon();
    let before = node_id_from_ping(&node);
    assert!(daemon.terminate().success());

    let _daemon = node.start_daemon();

    assert_eq!(node_id_from_ping(&node), before);
}

#[test]
fn a_second_daemon_refuses_to_start() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let stderr = stderr_of_failure(&node.cy("daemon").output().unwrap());

    let expected = format!(
        "error: cloneyard daemon is already running ({})\n",
        node.socket().display()
    );
    assert_eq!(stderr, expected);
}

#[test]
fn the_daemon_exits_cleanly_on_sigterm() {
    let node = Node::new();

    let status = node.start_daemon().terminate();

    assert!(status.success(), "{status}");
    assert!(!node.socket().exists());
}

#[test]
fn ping_fails_when_no_daemon_runs() {
    let node = Node::new();

    let stderr = stderr_of_failure(&node.cy("ping").output().unwrap());

    assert!(
        stderr.starts_with("error: cloneyard daemon is not running"),
        "{stderr}"
    );
}

#[test]
fn rpc_schema_prints_the_committed_schema() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let output = node.cy("rpc").arg("schema").output().unwrap();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), SCHEMA);
}

#[test]
fn rpc_schema_fails_like_ping_when_no_daemon_runs() {
    let node = Node::new();

    let schema = stderr_of_failure(&node.cy("rpc").arg("schema").output().unwrap());

    assert_eq!(
        schema,
        stderr_of_failure(&node.cy("ping").output().unwrap())
    );
}

#[test]
fn the_daemon_refuses_an_invalid_node_toml() {
    let node = Node::new();
    let config_dir = node.home.path().join("config").join("cloneyard");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("node.toml"), "colour = \"red\"\n").unwrap();

    let stderr = stderr_of_failure(&node.cy("daemon").output().unwrap());

    assert!(stderr.contains("node.toml"), "{stderr}");
    assert!(stderr.contains("unknown field `colour`"), "{stderr}");
}

#[test]
fn the_daemon_refuses_an_invalid_rust_log_and_says_why_once() {
    let node = Node::new();

    let output = node
        .cy("daemon")
        .env("RUST_LOG", "cloneyard=nonsense")
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        concat!(
            "error: invalid RUST_LOG: error parsing level filter: expected one of ",
            "\"off\", \"error\", \"warn\", \"info\", \"debug\", \"trace\", or a number 0-5\n",
        )
    );
}

#[test]
fn an_invalid_rust_log_field_filter_keeps_the_regex_error() {
    let node = Node::new();

    let output = node
        .cy("daemon")
        .env("RUST_LOG", "[{x=/(}]")
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        concat!(
            "error: invalid RUST_LOG: invalid field filter: error building NFA: ",
            "error parsing regex: regex parse error:\n",
            "    /(\n",
            "     ^\n",
            "error: unclosed group\n",
        )
    );
}

#[test]
fn commands_stop_without_an_absolute_xdg_runtime_dir() {
    let node = Node::new();

    let unset = node
        .cy("ping")
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    let relative = node
        .cy("ping")
        .env("XDG_RUNTIME_DIR", "run")
        .output()
        .unwrap();

    for output in [unset, relative] {
        let stderr = stderr_of_failure(&output);
        assert!(
            stderr.contains("XDG_RUNTIME_DIR is not an absolute path"),
            "{stderr}"
        );
    }
}

#[test]
fn reads_node_toml_from_home_when_xdg_config_home_is_relative() {
    let node = Node::new();
    let config_dir = node.home.path().join(".config").join("cloneyard");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("node.toml"), "colour = \"red\"\n").unwrap();

    let output = node
        .cy("daemon")
        .env("XDG_CONFIG_HOME", "config")
        .output()
        .unwrap();

    let stderr = stderr_of_failure(&output);
    assert!(
        stderr.contains(&config_dir.join("node.toml").display().to_string()),
        "{stderr}"
    );
}

#[test]
fn keeps_the_database_in_home_when_xdg_data_home_is_relative() {
    let node = Node::new();
    let mut daemon = node.cy("daemon");
    daemon.env("XDG_DATA_HOME", "data");

    let _daemon = node.spawn(daemon);

    let database = node.home.path().join(".local/share/cloneyard/cloneyard.db");
    assert!(database.exists(), "{}", database.display());
}

#[test]
fn the_log_names_a_file_dropped_from_a_spool_without_control_characters() {
    let node = Node::new();
    let clone = "data/cloneyard/clones/01KDFZ00000000000000000001";
    let spool = node.home.path().join(clone).join("spool");
    fs::create_dir_all(&spool).unwrap();
    fs::write(spool.join("\u{1b}]0;planted\u{7}.json"), "{}").unwrap();
    let log = node.home.path().join("log");
    let mut daemon = node.cy("daemon");
    daemon
        .stdout(Stdio::null())
        .stderr(File::create(&log).unwrap());

    let _daemon = Daemon(daemon.spawn().unwrap());

    let mut dropped = String::new();
    wait_until("the daemon to drop the file", || {
        let logged = fs::read_to_string(&log).unwrap();
        let line = logged
            .lines()
            .find(|line| line.contains("dropped a file of the spool"));
        dropped = line.unwrap_or_default().to_owned();
        !dropped.is_empty()
    });
    assert!(!dropped.contains(char::is_control), "{dropped:?}");
    assert!(
        dropped.contains(r"spool/\u{1b}]0;planted\u{7}.json"),
        "{dropped:?}"
    );
}

#[test]
fn the_log_names_a_hidden_path_in_node_toml_that_is_missing() {
    let node = Node::new();
    let home = node.home.path();
    let config = home.join("config/cloneyard/node.toml");
    let hidden = "[sandbox]\nhidden = [\"~/notes.txt\", \"~/ntoes.txt\"]\n";
    fs::write(&config, format!("{NODE_TOML}{hidden}")).unwrap();
    fs::write(home.join("notes.txt"), "").unwrap();
    let log = home.join("log");
    let mut daemon = node.cy("daemon");
    daemon
        .stdout(Stdio::null())
        .stderr(File::create(&log).unwrap());

    let _daemon = Daemon(daemon.spawn().unwrap());

    wait_until("the daemon to listen", || {
        UnixStream::connect(node.socket()).is_ok()
    });
    let logged = fs::read_to_string(&log).unwrap();
    let warned: Vec<&str> = logged
        .lines()
        .filter_map(|line| line.split_once("cannot find ").map(|(_, rest)| rest))
        .collect();
    assert_eq!(
        warned,
        [format!(
            "{}/ntoes.txt, which {} hides from clones",
            home.display(),
            config.display()
        )]
    );
}

#[test]
fn the_log_names_the_secrets_that_node_toml_could_let_clones_get_without_their_values() {
    let node = Node::new();
    let config = node.home.path().join("config/cloneyard/node.toml");
    fs::write(
        &config,
        format!("{NODE_TOML}[sandbox]\nenv = [\"NPM_TOKEN\"]\n"),
    )
    .unwrap();
    let log = node.home.path().join("log");
    let mut daemon = node.cy("daemon");
    daemon
        .envs(
            [
                "NPM_TOKEN",
                "GITHUB_TOKEN",
                "DB_PASSWORD",
                "ANTHROPIC_API_KEY",
            ]
            .map(|name| (name, "hunter2")),
        )
        .stdout(Stdio::null())
        .stderr(File::create(&log).unwrap());

    let _daemon = Daemon(daemon.spawn().unwrap());
    wait_until("the daemon to listen", || {
        UnixStream::connect(node.socket()).is_ok()
    });

    let logged = fs::read_to_string(&log).unwrap();
    let expected = format!(
        "clones don't get DB_PASSWORD, GITHUB_TOKEN, which are named like secrets, \
         unless env under [sandbox] in {} names them",
        config.display()
    );
    assert!(logged.contains(&expected), "{logged}");
    assert!(!logged.contains("hunter2"), "{logged}");
}

#[test]
fn project_add_adds_the_current_directory_and_prints_the_name_and_id_of_the_project() {
    let node = Node::new();
    let app = repo(&node.home.path().join("app"));
    let _daemon = node.start_daemon();

    let output = node
        .cy("project")
        .args(["add", "."])
        .current_dir(&app)
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    let id = stdout
        .lines()
        .next()
        .and_then(|added| added.strip_prefix("added project app ("))
        .and_then(|rest| rest.strip_suffix(")"))
        .unwrap_or_else(|| panic!("unexpected output: {stdout:?}"));
    assert_eq!(id.len(), 26, "{id}");
}

#[test]
fn project_add_adds_a_project_without_a_repo_from_a_name_and_projects_lists_it() {
    let node = Node::new();
    let crm = node.home.path().join("crm");
    fs::create_dir(&crm).unwrap();
    let _daemon = node.start_daemon();

    let output = node
        .cy("project")
        .args(["add", "crm"])
        .current_dir(node.home.path())
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.starts_with("added project crm (") && stdout.ends_with(")\n"),
        "{stdout:?}"
    );
    assert_eq!(
        stdout_of_success(&node.cy("projects").output().unwrap()),
        "crm\n"
    );
}

#[test]
fn project_add_refuses_a_name_with_another_name() {
    let node = Node::new();

    let output = node
        .cy("project")
        .args(["add", "crm", "--name", "web"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: --name goes with a path, and crm is a name; write ./crm for the directory\n"
    );
}

#[test]
fn projects_lists_the_projects_with_their_paths_and_remotes_after_a_restart() {
    let node = Node::new();
    let web = repo(&node.home.path().join("web"));
    set_origin(&web, "git@github.com:acme/web.git");
    let api = repo(&node.home.path().join("code").join("api"));
    let daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &web));
    stdout_of_success(
        &node
            .cy("project")
            .arg("add")
            .arg(&api)
            .args(["--name", "backend"])
            .output()
            .unwrap(),
    );
    assert!(daemon.terminate().success());
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("projects").output().unwrap());

    let width = api
        .display()
        .to_string()
        .len()
        .max(web.display().to_string().len());
    assert_eq!(
        stdout,
        format!(
            "backend  api  {}\nweb      web  {:width$}  github.com/acme/web\n",
            api.display(),
            web.display().to_string()
        )
    );
}

#[test]
fn projects_lists_the_remote_that_a_repo_got_while_the_daemon_was_down() {
    let node = Node::new();
    let app = repo(&node.home.path().join("app"));
    let daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &app));
    assert!(daemon.terminate().success());
    set_origin(&app, "https://github.com/acme/app.git");
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("projects").output().unwrap());

    assert_eq!(
        stdout,
        format!("app  app  {}  github.com/acme/app\n", app.display())
    );
}

#[test]
fn repo_add_adds_repos_to_a_project_and_projects_lists_them_after_a_restart() {
    let node = Node::new();
    let daemon = node.start_daemon();
    let (backend, frontend) = add_crm(&node);
    assert!(daemon.terminate().success());
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("projects").output().unwrap());

    assert_eq!(
        stdout,
        format!(
            "crm  crm-backend   {}   gitlab.example.com/crm/backend\n\
             crm  crm-frontend  {}  gitlab.example.com/crm/frontend\n",
            backend.display(),
            frontend.display()
        )
    );
}

#[test]
fn repo_add_names_the_project_path_remote_or_name_it_cannot_take() {
    let node = Node::new();
    let notes = node.home.path().join("notes");
    fs::create_dir(&notes).unwrap();
    let app = repo(&node.home.path().join("app"));
    let copy = repo(&node.home.path().join("copy").join("crm-backend"));
    set_origin(&copy, "ssh://git@gitlab.example.com:2222/crm/backend");
    let other = repo(&node.home.path().join("other").join("crm-backend"));
    let _daemon = node.start_daemon();
    add_crm(&node);
    stdout_of_success(&project_add(&node, &app));
    let repo_add = |args: &[&OsStr]| {
        let output = node.cy("repo").arg("add").args(args).output().unwrap();
        stderr_of_failure(&output)
    };

    let messages = [
        repo_add(&["web".as_ref(), other.as_os_str()]),
        repo_add(&["crm".as_ref(), notes.as_os_str()]),
        repo_add(&["crm".as_ref(), app.as_os_str()]),
        repo_add(&["crm".as_ref(), copy.as_os_str()]),
        repo_add(&["crm".as_ref(), other.as_os_str()]),
    ];

    assert_eq!(
        messages,
        [
            "error: no project web\n".to_owned(),
            format!("error: {} is not in a git working tree\n", notes.display()),
            format!("error: {} is already in project app\n", app.display()),
            "error: gitlab.example.com/crm/backend is already in project crm as repo crm-backend\n"
                .to_owned(),
            "error: project crm already has a repo crm-backend\n".to_owned(),
        ]
    );
}

#[test]
fn projects_prints_nothing_without_projects() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("projects").output().unwrap());

    assert_eq!(stdout, "");
}

#[test]
fn project_add_names_the_path_that_is_not_in_a_git_working_tree() {
    let node = Node::new();
    let notes = node.home.path().join("notes");
    fs::create_dir(&notes).unwrap();
    let _daemon = node.start_daemon();

    let stderr = stderr_of_failure(&project_add(&node, &notes));

    assert_eq!(
        stderr,
        format!("error: {} is not in a git working tree\n", notes.display())
    );
}

#[test]
fn project_add_repo_add_and_repo_scan_print_what_git_says_about_a_repo_it_cannot_read() {
    let node = Node::new();
    let app = repo(&node.home.path().join("app"));
    let config = app.join(".git/config");
    let valid = fs::read_to_string(&config).unwrap();
    fs::write(config, valid + "[core\n").unwrap();
    let _daemon = node.start_daemon();
    add_crm(&node);
    let mut repo_add = node.cy("repo");
    repo_add.args(["add", "crm"]).arg(&app);
    let mut repo_scan = node.cy("repo");
    repo_scan.arg("scan").arg(&app);

    let messages = [
        stderr_of_failure(&project_add(&node, &app)),
        stderr_of_failure(&repo_add.output().unwrap()),
        stderr_of_failure(&repo_scan.output().unwrap()),
    ];

    let start = format!(
        "error: Internal error (-32603): cannot read the repo at {}: fatal: ",
        app.display()
    );
    for message in messages {
        assert!(
            message.starts_with(&start) && message.contains(".git/config"),
            "{message}"
        );
    }
}

#[test]
fn project_add_names_the_project_that_has_the_repo_already() {
    let node = Node::new();
    let app = repo(&node.home.path().join("app"));
    let _daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &app));

    let output = node
        .cy("project")
        .arg("add")
        .arg(&app)
        .args(["--name", "other"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        format!("error: {} is already in project app\n", app.display())
    );
}

#[test]
fn project_add_names_the_project_and_the_repo_that_have_the_remote_already() {
    let node = Node::new();
    let first = repo(&node.home.path().join("app"));
    set_origin(&first, "git@github.com:acme/app.git");
    let second = repo(&node.home.path().join("work").join("app"));
    set_origin(&second, "https://github.com/acme/app");
    let _daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &first));

    let output = node
        .cy("project")
        .arg("add")
        .arg(&second)
        .args(["--name", "other"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: github.com/acme/app is already in project app as repo app\n"
    );
}

#[test]
fn project_add_names_the_project_whose_name_is_taken() {
    let node = Node::new();
    let first = repo(&node.home.path().join("code").join("app"));
    let second = repo(&node.home.path().join("work").join("app"));
    let _daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &first));

    let stderr = stderr_of_failure(&project_add(&node, &second));

    assert_eq!(stderr, "error: project app already exists\n");
}

#[test]
fn project_add_fails_as_an_internal_error_when_the_daemon_finds_no_git() {
    let node = Node::new();
    let app = repo(&node.home.path().join("app"));
    let mut daemon = node.cy("daemon");
    daemon.env("PATH", node.home.path().join("empty"));
    let _daemon = node.spawn(daemon);

    let stderr = stderr_of_failure(&project_add(&node, &app));

    assert_eq!(
        stderr,
        format!(
            "error: Internal error (-32603): cannot read the repo at {}: cannot run git: No such file or directory (os error 2)\n",
            app.display()
        )
    );
}

#[test]
fn project_add_refuses_a_path_that_is_not_utf_8() {
    let node = Node::new();
    let path = node.home.path().join(OsStr::from_bytes(b"caf\xe9"));

    let stderr = stderr_of_failure(&project_add(&node, &path));

    assert_eq!(
        stderr,
        format!("error: {} is not valid UTF-8\n", path.display())
    );
}

fn assert_no_accounts(node: &Node) {
    assert_eq!(
        stdout_of_success(&node.cy("accounts").output().unwrap()),
        ""
    );
    let left: Vec<PathBuf> = fs::read_dir(accounts_dir(node))
        .map_or_default(|entries| entries.map(|entry| entry.unwrap().path()).collect());
    assert_eq!(left, Vec::<PathBuf>::new());
}

/// The account id in `added account <name> (<id>)`, after the greeting when `greeted`.
fn id_from_account_add(stdout: &str, name: &str, greeted: bool) -> String {
    let rest = if greeted {
        stdout.strip_prefix("Hello there.\n")
    } else {
        Some(stdout)
    };
    let id = rest
        .and_then(|rest| rest.strip_prefix(&format!("added account {name} (")))
        .and_then(|rest| rest.strip_suffix(")\n"))
        .unwrap_or_else(|| panic!("unexpected output: {stdout:?}"));
    assert_eq!(id.len(), 26, "{id}");
    id.to_owned()
}

#[test]
fn account_add_greets_the_first_account_only_and_prints_the_name_and_id() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let _daemon = node.start_daemon();

    let first = stdout_of_success(&account_add(&node, "personal").output().unwrap());
    let second = stdout_of_success(&account_add(&node, "work").output().unwrap());

    id_from_account_add(&first, "personal", true);
    id_from_account_add(&second, "work", false);
}

#[test]
fn accounts_lists_the_accounts_with_their_providers_and_directories_after_a_restart() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let daemon = node.start_daemon();
    stdout_of_success(&account_add(&node, "work").output().unwrap());
    stdout_of_success(&account_add(&node, "me").output().unwrap());
    assert!(daemon.terminate().success());
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("accounts").output().unwrap());

    assert_eq!(
        stdout,
        format!(
            "me    claude-code  {}\nwork  claude-code  {}\n",
            claude_dir(&node, "me").display(),
            claude_dir(&node, "work").display()
        )
    );
}

#[test]
fn accounts_prints_nothing_without_accounts() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let stdout = stdout_of_success(&node.cy("accounts").output().unwrap());

    assert_eq!(stdout, "");
}

#[test]
fn account_add_marks_the_onboarding_done_and_keeps_what_the_login_wrote() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let _daemon = node.start_daemon();

    stdout_of_success(&account_add(&node, "personal").output().unwrap());

    let config = claude_dir(&node, "personal").join(".claude.json");
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"hasCompletedOnboarding": true, "numStartups": 0})
    );
    let mode = fs::metadata(&config).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
}

#[test]
fn account_add_refuses_a_taken_name_before_claude_runs() {
    let node = Node::new();
    fake_claude(&node, &format!("echo login >> \"$HOME/logins\"\n{LOG_IN}"));
    let _daemon = node.start_daemon();
    stdout_of_success(&account_add(&node, "personal").output().unwrap());

    let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

    assert_eq!(stderr, "error: account personal already exists\n");
    let logins = fs::read_to_string(node.home.path().join("logins")).unwrap();
    assert_eq!(logins, "login\n");
}

#[test]
fn account_add_refuses_a_name_that_is_not_one_path_component_before_anything_else() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);

    for name in ["", ".", "..", "me/work"] {
        let stderr = stderr_of_failure(&account_add(&node, name).output().unwrap());

        assert_eq!(
            stderr,
            format!(
                "error: invalid account name {name:?}: it names a directory, \
                 so it can't be empty, \".\", \"..\" or contain \"/\"\n"
            )
        );
    }
    assert!(!accounts_dir(&node).exists());
}

#[test]
fn account_add_adds_nothing_when_the_login_fails_or_logs_nothing_in() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    for login in ["exit 1", "exit 0"] {
        fake_claude(&node, login);

        let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

        assert_eq!(
            stderr, "error: claude auth login did not log in, so account personal was not added\n",
            "{login}"
        );
        assert_no_accounts(&node);
    }
}

#[test]
fn account_add_adds_nothing_when_ctrl_c_stops_the_login() {
    let node = Node::new();
    let started = node.home.path().join("login-started");
    fake_claude(&node, "touch \"$HOME/login-started\"\nexec sleep 30");
    let _daemon = node.start_daemon();
    let cy = account_add(&node, "personal")
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the login to start", || started.exists());

    let group = format!("-{}", cy.id());
    let kill = Command::new("kill")
        .args(["-INT", "--", &group])
        .status()
        .unwrap();
    let output = cy.wait_with_output().unwrap();

    assert!(kill.success());
    assert_eq!(
        stderr_of_failure(&output),
        "error: claude auth login did not log in, so account personal was not added\n"
    );
    assert_no_accounts(&node);
}

#[test]
fn account_add_adds_nothing_when_the_daemon_stops_during_the_login() {
    let node = Node::new();
    let daemon = node.start_daemon();
    let socket = node.socket();
    fake_claude(
        &node,
        &format!(
            "{LOG_IN}\nkill -TERM {}\nwhile [ -e '{}' ]; do sleep 0.01; done",
            daemon.0.id(),
            socket.display()
        ),
    );

    let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

    assert_eq!(
        stderr,
        format!(
            "error: cloneyard daemon is not running ({})\n",
            socket.display()
        )
    );
    assert!(!accounts_dir(&node).join("personal").exists());
}

#[test]
fn account_add_names_the_directory_it_cannot_remove_after_a_failed_login() {
    let node = Node::new();
    fake_claude(
        &node,
        "touch \"$CLAUDE_CONFIG_DIR/cache\"\nchmod 500 \"$CLAUDE_CONFIG_DIR\"",
    );
    let _daemon = node.start_daemon();

    let output = account_add(&node, "work").output().unwrap();

    let home = accounts_dir(&node).join("work");
    fs::set_permissions(home.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        stderr_of_failure(&output),
        format!(
            "error: claude auth login did not log in, so account work was not added; \
             also cannot remove {}: Permission denied (os error 13)\n",
            home.display()
        )
    );
}

#[test]
fn account_add_leaves_a_directory_it_did_not_create_alone() {
    let node = Node::new();
    let home = accounts_dir(&node).join("personal");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("notes"), "mine\n").unwrap();
    fake_claude(&node, &format!("touch \"$HOME/login-ran\"\n{LOG_IN}"));
    let _daemon = node.start_daemon();

    let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

    assert_eq!(
        stderr,
        format!(
            "error: cannot create {}: File exists (os error 17)\n",
            home.display()
        )
    );
    assert_eq!(fs::read_to_string(home.join("notes")).unwrap(), "mine\n");
    assert!(!node.home.path().join("login-ran").exists());
}

#[test]
fn account_add_runs_claude_without_the_variables_that_would_log_it_in_another_way() {
    let node = Node::new();
    fake_claude(&node, &format!("env > \"$HOME/claude-env\"\n{LOG_IN}"));
    let _daemon = node.start_daemon();

    let output = account_add(&node, "personal")
        .env("ANTHROPIC_API_KEY", "sk-ant-test")
        .env("ANTHROPIC_AUTH_TOKEN", "test")
        .env("CLAUDE_CODE_OAUTH_TOKEN", "test")
        .env("CLAUDE_CONFIG_DIR", node.home.path().join(".claude"))
        .env("CLAUDECODE", "1")
        .output()
        .unwrap();

    stdout_of_success(&output);
    let env = fs::read_to_string(node.home.path().join("claude-env")).unwrap();
    let names: Vec<&str> = env
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .filter(|name| name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE"))
        .collect();
    assert_eq!(names, ["CLAUDE_CONFIG_DIR"]);
    let config_dir = accounts_dir(&node).join("personal").join("claude");
    assert!(
        env.contains(&format!("CLAUDE_CONFIG_DIR={}\n", config_dir.display())),
        "{env}"
    );
}

#[test]
fn account_add_fails_without_claude_and_adds_nothing() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let output = node
        .cy("account")
        .args(["add", "personal"])
        .env("PATH", node.home.path().join("empty"))
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: cannot run claude: No such file or directory (os error 2)\n"
    );
    assert_no_accounts(&node);
}

#[test]
fn account_add_names_claude_auth_status_when_it_prints_no_json() {
    let node = Node::new();
    fake_claude_with_status(&node, LOG_IN, "echo 'no status' >&2\nexit 1");
    let _daemon = node.start_daemon();

    let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

    assert_eq!(
        stderr,
        "error: invalid output of claude auth status: no status: \
         EOF while parsing a value at line 1 column 0\n"
    );
    assert_no_accounts(&node);
}

#[test]
fn account_add_names_the_claude_json_that_is_not_an_object() {
    let node = Node::new();
    fake_claude(
        &node,
        &format!("{LOG_IN}\necho '[]' > \"$CLAUDE_CONFIG_DIR/.claude.json\""),
    );
    let _daemon = node.start_daemon();

    let stderr = stderr_of_failure(&account_add(&node, "personal").output().unwrap());

    let config = accounts_dir(&node).join("personal/claude/.claude.json");
    assert_eq!(
        stderr,
        format!(
            "error: invalid {}: invalid type: sequence, expected a map at line 1 column 0\n",
            config.display()
        )
    );
    assert_no_accounts(&node);
}

/// A node whose account `personal` has the login `old` of me@example.com, and its daemon.
fn node_with_a_login() -> (Node, Daemon) {
    let node = Node::new();
    fake_claude(&node, &log_in_as("me@example.com", "old"));
    let daemon = node.start_daemon();
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    (node, daemon)
}

/// Asserts that account `personal` has the login `token`, and that no other login was left behind.
fn assert_login(node: &Node, token: &str) {
    let login = claude_dir(node, "personal").join(".credentials.json");
    assert_eq!(fs::read_to_string(login).unwrap(), format!("{token}\n"));
    let left =
        fs::read_dir(node.home.path().join("data/cloneyard/work")).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}

#[test]
fn account_login_gives_the_account_a_new_login_and_keeps_the_rest_of_its_directory() {
    let (node, _daemon) = node_with_a_login();
    let dir = claude_dir(&node, "personal");
    fs::write(dir.join("history.jsonl"), "mine\n").unwrap();
    let config = fs::read(dir.join(".claude.json")).unwrap();
    let accounts = stdout_of_success(&node.cy("accounts").output().unwrap());
    let new = log_in_as("me@example.com", "new");
    fake_claude(
        &node,
        &format!("{new}\ntouch \"$CLAUDE_CONFIG_DIR/history.jsonl\""),
    );

    let stdout = stdout_of_success(&account_login(&node, "personal").output().unwrap());

    assert_eq!(
        stdout,
        "log in as me@example.com (Acme)\naccount personal has a new login\n"
    );
    assert_login(&node, "new");
    assert_eq!(fs::read(dir.join("history.jsonl")).unwrap(), b"mine\n");
    assert_eq!(fs::read(dir.join(".claude.json")).unwrap(), config);
    assert_eq!(
        stdout_of_success(&node.cy("accounts").output().unwrap()),
        accounts
    );
}

#[test]
fn account_login_runs_in_a_private_working_directory() {
    let (node, _daemon) = node_with_a_login();
    let new = log_in_as("me@example.com", "new");
    fake_claude(
        &node,
        &format!(
            "{new}\nprintf '%s ' \"$CLAUDE_CONFIG_DIR\" > \"$HOME/login-dir\"\n\
             stat -c %a \"$CLAUDE_CONFIG_DIR\" >> \"$HOME/login-dir\""
        ),
    );

    stdout_of_success(&account_login(&node, "personal").output().unwrap());

    let login_dir = fs::read_to_string(node.home.path().join("login-dir")).unwrap();
    let prefix = node.home.path().join("data/cloneyard/work/login-");
    assert!(
        login_dir.starts_with(prefix.to_str().unwrap()) && login_dir.ends_with(" 700\n"),
        "{login_dir}"
    );
}

#[test]
fn account_login_keeps_the_old_login_when_the_new_one_fails_or_logs_nothing_in() {
    let (node, _daemon) = node_with_a_login();

    for login in ["exit 1", "exit 0"] {
        fake_claude(&node, login);

        let stderr = stderr_of_failure(&account_login(&node, "personal").output().unwrap());

        assert_eq!(
            stderr,
            "error: claude auth login did not log in, so account personal keeps its old login\n",
            "{login}"
        );
        assert_login(&node, "old");
    }
}

#[test]
fn account_login_keeps_the_old_login_when_ctrl_c_stops_the_new_one() {
    let (node, _daemon) = node_with_a_login();
    let started = node.home.path().join("login-started");
    fake_claude(&node, "touch \"$HOME/login-started\"\nexec sleep 30");
    let cy = account_login(&node, "personal")
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the login to start", || started.exists());

    let group = format!("-{}", cy.id());
    let kill = Command::new("kill")
        .args(["-INT", "--", &group])
        .status()
        .unwrap();
    let output = cy.wait_with_output().unwrap();

    assert!(kill.success());
    assert_eq!(
        stderr_of_failure(&output),
        "error: claude auth login did not log in, so account personal keeps its old login\n"
    );
    assert_login(&node, "old");
}

#[test]
fn account_login_refuses_the_login_of_another_claude_account() {
    let (node, _daemon) = node_with_a_login();
    fake_claude(&node, &log_in_as("work@example.com", "new"));

    let stderr = stderr_of_failure(&account_login(&node, "personal").output().unwrap());

    assert_eq!(
        stderr,
        "error: that is the login of work@example.com (Acme), \
         so account personal keeps its old one, of me@example.com (Acme)\n"
    );
    assert_login(&node, "old");
}

#[test]
fn account_login_refuses_a_login_that_names_no_claude_account() {
    let (node, _daemon) = node_with_a_login();
    fake_claude(&node, LOG_IN);

    let stderr = stderr_of_failure(&account_login(&node, "personal").output().unwrap());

    assert_eq!(
        stderr,
        "error: claude auth login did not say whose login it is, \
         so account personal keeps its old one\n"
    );
    assert_login(&node, "old");
}

#[test]
fn account_login_refuses_an_account_without_a_known_login_or_that_the_node_does_not_have_before_claude_runs()
 {
    let (node, _daemon) = node_with_a_login();
    let config = claude_dir(&node, "personal").join(".claude.json");
    fs::write(&config, "{}").unwrap();
    fake_claude(&node, "touch \"$HOME/login-ran\"");

    let stderr = ["personal", "work"]
        .map(|name| stderr_of_failure(&account_login(&node, name).output().unwrap()));

    assert_eq!(
        stderr,
        [
            format!(
                "error: cannot tell which Claude account personal was logged in to: {} names none\n",
                config.display()
            ),
            "error: no account work\n".to_owned()
        ]
    );
    assert!(!node.home.path().join("login-ran").exists());
    assert_login(&node, "old");
}
