use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;

use common::{Node, committed_repo, entries, stderr_of_failure, stdout_of_success};

mod common;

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

#[test]
fn repo_scan_of_a_url_scans_a_clone_and_removes_it() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[("CLAUDE.md", "# App\n")]);
    let url = format!("file://{}", origin.display());

    let output = node.cy("repo").args(["scan", &url]).output().unwrap();

    let stdout = stdout_of_success(&output);
    assert!(stdout.starts_with(&format!("{url} at main ")), "{stdout}");
    assert!(stdout.ends_with("Agent files  CLAUDE.md\n"), "{stdout}");
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn repo_scan_of_a_url_removes_the_clone_that_failed() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let url = format!("file://{}", node.home.path().join("missing").display());

    let output = node.cy("repo").args(["scan", &url]).output().unwrap();

    assert_eq!(
        stderr_of_failure(&output).lines().last().unwrap(),
        format!("error: cannot clone {url}: git clone exit status: 128")
    );
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

/// Makes `ssh` in the node's git config run `ssh` in its home, a script that serves `origin` whatever repo it is asked for, after `before`.
fn fake_ssh(node: &Node, origin: &Path, before: &str) {
    let ssh = node.home.path().join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\n{before}\nexec git-upload-pack '{}'\n",
            origin.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        node.home.path().join(".gitconfig"),
        format!(
            "[core]\n\tsshCommand = {}\n[ssh]\n\tvariant = simple\n",
            ssh.display()
        ),
    )
    .unwrap();
}

#[test]
fn repo_scan_of_a_url_clones_into_a_private_directory_in_the_data_dir_and_not_the_temporary_one() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[]);
    let tmp = node.home.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    let seen = node.home.path().join("seen");
    fake_ssh(
        &node,
        &origin,
        &format!(
            "{{ ls -A \"$TMPDIR\"; stat -c %a '{work}' '{work}'/scan-*; ls '{work}'/scan-*; }} > '{}'",
            seen.display(),
            work = node.work().display()
        ),
    );

    let output = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();

    stdout_of_success(&output);
    assert_eq!(fs::read_to_string(seen).unwrap(), "700\n700\nrepo\n");
    assert_eq!(entries(&tmp), Vec::<String>::new());
}

#[test]
fn repo_scan_of_a_url_with_a_remote_heads_the_scan_with_the_remote_it_is_kept_under() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[("README.md", "# App\n")]);
    fake_ssh(&node, &origin, "");

    let output = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.starts_with("example.com/acme/app at main "),
        "{stdout}"
    );
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn repo_scan_of_a_url_removes_the_clone_when_ctrl_c_stops_it() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[]);
    let started = node.home.path().join("clone-started");
    fake_ssh(
        &node,
        &origin,
        &format!("touch '{}'\nsleep 30", started.display()),
    );
    let cy = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    common::wait_until("the clone to start", || started.exists());

    let group = format!("-{}", cy.id());
    let kill = Command::new("kill")
        .args(["-INT", "--", &group])
        .status()
        .unwrap();
    let output = cy.wait_with_output().unwrap();

    assert!(kill.success());
    assert_eq!(
        stderr_of_failure(&output).lines().last().unwrap(),
        "error: interrupted, so ssh://git@example.com/acme/app.git was not scanned"
    );
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn the_next_start_of_the_daemon_removes_the_clone_of_a_killed_repo_scan() {
    let node = Node::new();
    let daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[]);
    let started = node.home.path().join("clone-started");
    fake_ssh(
        &node,
        &origin,
        &format!("touch '{}'\nsleep 30", started.display()),
    );
    let mut cy = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    common::wait_until("the clone to start", || started.exists());
    let group = format!("-{}", cy.id());
    let kill = Command::new("kill")
        .args(["-KILL", "--", &group])
        .status()
        .unwrap();
    cy.wait().unwrap();
    let left = entries(&node.work()).len();

    daemon.terminate();
    let _daemon = node.start_daemon();

    assert!(kill.success());
    assert_eq!(left, 1);
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn repo_scan_of_a_url_says_that_it_was_interrupted_when_ctrl_c_has_ended_git_first() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[]);
    fake_ssh(&node, &origin, "kill -INT $PPID");

    let output = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output).lines().last().unwrap(),
        "error: interrupted, so ssh://git@example.com/acme/app.git was not scanned"
    );
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}
