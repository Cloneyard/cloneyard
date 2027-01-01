use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{Node, committed_repo, set_origin, stderr_of_failure, stdout_of_success};

mod common;

const COMPOSER: &str = r#"{"scripts": {"test": "pest"}}"#;

/// A repo `crm-backend` on `main` with a `composer.json` and a `package.json`, given as its canonical path.
fn backend(node: &Node) -> PathBuf {
    let path = node.home.path().join("code").join("crm-backend");
    committed_repo(
        &path,
        &[("composer.json", COMPOSER), ("package.json", "{}")],
    );
    fs::canonicalize(path).unwrap()
}

fn add_crm(node: &Node) {
    stdout_of_success(&node.cy("project").args(["add", "crm"]).output().unwrap());
}

fn repo_add(node: &Node, path: &Path, args: &[&str]) -> Output {
    node.cy("repo")
        .args(["add", "crm"])
        .arg(path)
        .args(args)
        .output()
        .unwrap()
}

fn prop_show(node: &Node, project: &str, repo: &str) -> String {
    let output = node
        .cy("prop")
        .args(["show", "--project", project, "--repo", repo])
        .output()
        .unwrap();
    stdout_of_success(&output)
}

fn short_head(path: &Path) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The lines of `stdout` after the first, which says what was added.
fn after_added(stdout: &str) -> Vec<&str> {
    stdout.lines().skip(1).collect()
}

#[test]
fn repo_add_with_yes_sets_every_property_the_scan_proposes() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let backend = backend(&node);
    add_crm(&node);

    let stdout = stdout_of_success(&repo_add(&node, &backend, &["--yes"]));

    assert!(
        stdout.starts_with("added repo crm-backend to project crm ("),
        "{stdout}"
    );
    assert_eq!(
        after_added(&stdout),
        [
            format!(
                "scanned {} at main {}",
                backend.display(),
                short_head(&backend)
            )
            .as_str(),
            "install = composer install && npm install (repo crm-backend)",
            "test = composer run test (repo crm-backend)",
            "branch = main (repo crm-backend)",
        ]
    );
    assert_eq!(
        prop_show(&node, "crm", "crm-backend"),
        "\
install           composer install && npm install  repo crm-backend
test              composer run test                repo crm-backend
lint              -
build             -
branch            main                             repo crm-backend
account           -
allowed-accounts  -
attribution       -
"
    );
}

#[test]
fn repo_add_without_a_terminal_prints_the_commands_that_set_the_proposals_and_sets_none() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let backend = backend(&node);
    add_crm(&node);

    let stdout = stdout_of_success(&repo_add(&node, &backend, &[]));

    assert_eq!(
        after_added(&stdout)[1..],
        [
            "the scan proposes these properties, which only a terminal or --yes sets:",
            "cy prop set install 'composer install && npm install' --project crm --repo crm-backend",
            "cy prop set test 'composer run test' --project crm --repo crm-backend",
            "cy prop set branch main --project crm --repo crm-backend",
        ]
    );
    assert!(
        prop_show(&node, "crm", "crm-backend")
            .starts_with("install           -\ntest              -\n"),
    );
}

#[test]
fn repo_add_proposes_no_property_that_the_profile_or_the_project_sets() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let backend = backend(&node);
    add_crm(&node);
    for args in [
        &["set", "test", "composer test"][..],
        &["set", "branch", "origin/main", "--project", "crm"],
    ] {
        stdout_of_success(&node.cy("prop").args(args).output().unwrap());
    }

    let stdout = stdout_of_success(&repo_add(&node, &backend, &["--yes"]));

    assert_eq!(
        after_added(&stdout)[1..],
        ["install = composer install && npm install (repo crm-backend)"]
    );
}

#[test]
fn project_add_of_a_path_proposes_the_properties_of_its_repo() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let backend = backend(&node);

    let output = node
        .cy("project")
        .arg("add")
        .arg(&backend)
        .args(["--name", "crm", "--yes"])
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    assert_eq!(
        after_added(&stdout)[1..],
        [
            "install = composer install && npm install (repo crm-backend)",
            "test = composer run test (repo crm-backend)",
            "branch = main (repo crm-backend)",
        ]
    );
}

#[test]
fn a_repo_without_a_commit_is_added_with_nothing_to_propose() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let empty = common::repo(&node.home.path().join("empty"));
    add_crm(&node);

    let stdout = stdout_of_success(&repo_add(&node, &empty, &["--yes"]));

    assert_eq!(
        after_added(&stdout),
        [format!("{} has no commit", empty.display())]
    );
}

#[test]
fn a_repo_that_cannot_be_scanned_stays_added_with_a_warning() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[("README.md", "# App\n")]);
    let allowed = Command::new("git")
        .arg("-C")
        .arg(&origin)
        .args(["config", "uploadpack.allowFilter", "true"])
        .status()
        .unwrap();
    assert!(allowed.success());
    let partial = node.home.path().join("partial");
    let status = Command::new("git")
        .args(["clone", "--quiet", "--filter=blob:none", "--no-checkout"])
        .arg(format!("file://{}", origin.display()))
        .arg(&partial)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .unwrap();
    assert!(status.success());
    let partial = fs::canonicalize(partial).unwrap();
    add_crm(&node);

    let output = repo_add(&node, &partial, &["--yes"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "cannot scan partial: {path} is a partial clone without the files of its commit; \
             cy repo scan {path} tries again\n",
            path = partial.display()
        )
    );
    assert!(prop_show(&node, "crm", "partial").starts_with("install"));
}

#[test]
fn repo_add_names_a_project_that_does_not_exist_before_any_scan() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let backend = backend(&node);

    let stderr = stderr_of_failure(&repo_add(&node, &backend, &["--yes"]));

    assert_eq!(stderr, "error: no project crm\n");
}

/// A repo `crm-backend` under `origin/` to clone from, and its `file://` URL.
fn origin(node: &Node) -> String {
    let path = node.home.path().join("origin").join("crm-backend");
    committed_repo(
        &path,
        &[("composer.json", COMPOSER), ("package.json", "{}")],
    );
    format!("file://{}", path.display())
}

/// `code/` in the node's home, where a URL is cloned.
fn code(node: &Node) -> PathBuf {
    let code = node.home.path().join("code");
    fs::create_dir_all(&code).unwrap();
    code
}

fn in_code(node: &Node, command: &str, args: &[&str]) -> Output {
    node.cy(command)
        .args(args)
        .current_dir(code(node))
        .output()
        .unwrap()
}

/// Has git in the node's home read `short` in a URL as `url`.
fn instead_of(node: &Node, short: &str, url: &str) {
    let config = format!("[url \"{url}\"]\n\tinsteadOf = {short}\n");
    fs::write(node.home.path().join(".gitconfig"), config).unwrap();
}

#[test]
fn repo_add_of_a_url_clones_it_where_git_would_and_proposes_its_properties() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let url = origin(&node);
    add_crm(&node);

    let output = in_code(&node, "repo", &["add", "crm", &url, "--yes"]);

    let stdout = stdout_of_success(&output);
    let backend = fs::canonicalize(code(&node).join("crm-backend")).unwrap();
    assert!(
        stdout.starts_with("added repo crm-backend to project crm ("),
        "{stdout}"
    );
    assert_eq!(
        after_added(&stdout)[1..],
        [
            "install = composer install && npm install (repo crm-backend)",
            "test = composer run test (repo crm-backend)",
            "branch = main (repo crm-backend)",
        ]
    );
    assert_eq!(
        stdout_of_success(&node.cy("projects").output().unwrap()),
        format!("crm  crm-backend  {}\n", backend.display())
    );
}

#[test]
fn repo_add_of_a_url_clones_it_into_the_directory_given() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let url = origin(&node);
    add_crm(&node);

    let output = in_code(&node, "repo", &["add", "crm", &url, "api/backend"]);

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.starts_with("added repo backend to project crm ("),
        "{stdout}"
    );
    assert!(code(&node).join("api/backend/composer.json").exists());
}

#[test]
fn project_add_of_a_url_clones_it_and_adds_a_project_named_after_its_directory() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let url = origin(&node);

    let output = in_code(&node, "project", &["add", &url, "--yes"]);

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.starts_with("added project crm-backend ("),
        "{stdout}"
    );
    assert_eq!(
        after_added(&stdout)[1..],
        [
            "install = composer install && npm install (repo crm-backend)",
            "test = composer run test (repo crm-backend)",
            "branch = main (repo crm-backend)",
        ]
    );
}

#[test]
fn a_url_is_refused_before_it_is_cloned_for_what_the_daemon_would_refuse() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let url = origin(&node);
    let backend = backend(&node);
    set_origin(&backend, "git@github.com:acme/crm-backend.git");
    instead_of(&node, "gh:", "git@github.com:");
    add_crm(&node);
    stdout_of_success(&repo_add(&node, &backend, &[]));

    let refusals = [
        in_code(&node, "repo", &["add", "web", &url, "web-backend"]),
        in_code(&node, "repo", &["add", "crm", &url, "copy/crm-backend"]),
        in_code(
            &node,
            "repo",
            &["add", "crm", "https://github.com/acme/crm-backend", "copy"],
        ),
        in_code(
            &node,
            "repo",
            &["add", "crm", "gh:acme/crm-backend.git", "copy"],
        ),
        in_code(&node, "repo", &["add", "crm", "gh:acme/crm-backend.git"]),
        in_code(&node, "project", &["add", "gh:acme/crm-backend.git", "crm"]),
        in_code(
            &node,
            "project",
            &["add", "https://github.com/acme/crm-backend", "copy"],
        ),
        in_code(&node, "project", &["add", &url, "copy", "--name", "crm"]),
    ]
    .map(|output| stderr_of_failure(&output));

    let taken =
        "error: github.com/acme/crm-backend is already in project crm as repo crm-backend\n";
    assert_eq!(
        refusals,
        [
            "error: no project web\n",
            "error: project crm already has a repo crm-backend\n",
            taken,
            taken,
            taken,
            taken,
            taken,
            "error: project crm already exists\n",
        ]
    );
    assert_eq!(
        fs::read_dir(code(&node))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>(),
        ["crm-backend"]
    );
}

#[test]
fn a_url_git_cannot_clone_adds_nothing() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_crm(&node);
    let missing = format!("file://{}", node.home.path().join("missing").display());

    let output = in_code(&node, "repo", &["add", "crm", &missing]);

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.ends_with(&format!(
            "error: cannot clone {missing}: git clone exit status: 128\n"
        )),
        "{stderr}"
    );
    assert!(!code(&node).join("missing").exists());
    assert_eq!(
        stdout_of_success(&node.cy("projects").output().unwrap()),
        "crm\n"
    );
}

#[test]
fn a_directory_goes_only_with_a_url() {
    let node = Node::new();

    let refusals = [
        node.cy("repo")
            .args(["add", "crm", "./app", "copy"])
            .output()
            .unwrap(),
        node.cy("project")
            .args(["add", "./app", "copy"])
            .output()
            .unwrap(),
        node.cy("repo")
            .args(["add", "crm", "https://example.com"])
            .output()
            .unwrap(),
    ]
    .map(|output| stderr_of_failure(&output));

    assert_eq!(
        refusals,
        [
            "error: a directory goes with a URL, and ./app is not one\n",
            "error: a directory goes with a URL, and ./app is not one\n",
            "error: cannot tell a directory from https://example.com; give one\n",
        ]
    );
}
