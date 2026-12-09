use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use common::{Node, stderr_of_failure, stdout_of_success};

mod common;

/// Commits `files` to a new repo at `path`, with no config but the repo's own.
fn committed_repo(path: &Path, files: &[(&str, &str)]) {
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

const WORKFLOW: &str = "\
name: CI
on: [push]
jobs:
  test:
    steps:
      - run: cargo test --locked
";

#[test]
fn repo_scan_shows_the_stack_commands_ci_licence_and_agent_files_of_a_repo() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let app = node.home.path().join("app");
    committed_repo(
        &app,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nedition = \"2024\"\nlicense = \"AGPL-3.0-only\"\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
            (".github/workflows/ci.yml", WORKFLOW),
            ("CLAUDE.md", "# App\n"),
        ],
    );
    fs::create_dir(app.join("notes")).unwrap();

    let output = node
        .cy("repo")
        .args(["scan", "notes"])
        .current_dir(&app)
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    let app = fs::canonicalize(&app).unwrap();
    let head = stdout.lines().next().unwrap();
    assert!(
        head.starts_with(&format!("{}/notes at main ", app.display())),
        "{stdout}"
    );
    for expected in [
        "  Cargo.toml  Rust, edition 2024\n",
        "  test   cargo test    Cargo.toml\n",
        "  .github/workflows/ci.yml  CI on push: test\n",
        "  runs                      cargo test --locked\n",
        "  src  1 line in 1 file\n",
        "Licence  AGPL-3.0-only (Cargo.toml)\n",
        "History  1 commit since 2026-11-05, 1 author\n",
        "Agent files  CLAUDE.md\n",
    ] {
        assert!(stdout.contains(expected), "{expected:?} in\n{stdout}");
    }
}

#[test]
fn repo_scan_runs_no_target_script_or_program_of_the_repos_config() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let ran = node.home.path().join("ran");
    let script = node.home.path().join("script");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}-config'\n", ran.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let ran = ran.display();
    let app = node.home.path().join("app");
    committed_repo(
        &app,
        &[
            (
                "Makefile",
                &format!("NOW := $(shell touch {ran}-shell)\ntest:\n\ttouch {ran}-make\n"),
            ),
            (
                "package.json",
                &format!(
                    r#"{{"scripts": {{"prepare": "touch {ran}-npm", "lint": "touch {ran}-npm"}}}}"#
                ),
            ),
        ],
    );
    for (key, value) in [
        ("core.fsmonitor", script.to_str().unwrap()),
        ("core.hooksPath", node.home.path().to_str().unwrap()),
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&app)
            .args(["config", key, value])
            .status()
            .unwrap();
        assert!(status.success());
    }
    fs::copy(&script, node.home.path().join("post-index-change")).unwrap();

    let output = node.cy("repo").arg("scan").arg(&app).output().unwrap();

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.contains("  test     make test     Makefile\n"),
        "{stdout}"
    );
    let left: Vec<String> = fs::read_dir(node.home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("ran"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
}

#[test]
fn repo_scan_names_the_path_outside_a_git_working_tree() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let notes = node.home.path().join("notes");
    fs::create_dir(&notes).unwrap();

    let output = node.cy("repo").arg("scan").arg(&notes).output().unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        format!("error: {} is not in a git working tree\n", notes.display())
    );
}
