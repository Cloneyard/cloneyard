use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{Node, committed_repo, stderr_of_failure, stdout_of_success};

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
