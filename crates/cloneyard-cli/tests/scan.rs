use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;

use common::{Node, stderr_of_failure, stdout_of_success};

mod common;

/// Commits `files` to a new repo at `path`, with no config but the repo's own.
fn committed_repo(path: &Path, files: &[(&str, &str)]) {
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

/// An empty directory in the node's home for `TMPDIR`.
fn temporary_dir(node: &Node) -> std::path::PathBuf {
    let tmp = node.home.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    tmp
}

fn entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn repo_scan_of_a_url_scans_a_clone_and_removes_it() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[("CLAUDE.md", "# App\n")]);
    let tmp = temporary_dir(&node);
    let url = format!("file://{}", origin.display());

    let output = node
        .cy("repo")
        .args(["scan", &url])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    assert!(stdout.starts_with(&format!("{url} at main ")), "{stdout}");
    assert!(stdout.ends_with("Agent files  CLAUDE.md\n"), "{stdout}");
    assert_eq!(entries(&tmp), Vec::<String>::new());
}

#[test]
fn repo_scan_of_a_url_removes_the_clone_that_failed() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let tmp = temporary_dir(&node);
    let url = format!("file://{}", node.home.path().join("missing").display());

    let output = node
        .cy("repo")
        .args(["scan", &url])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output).lines().last().unwrap(),
        format!("error: cannot clone {url}: git clone exit status: 128")
    );
    assert_eq!(entries(&tmp), Vec::<String>::new());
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
fn repo_scan_of_a_url_with_a_remote_heads_the_scan_with_the_remote_it_is_kept_under() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let origin = node.home.path().join("origin");
    committed_repo(&origin, &[("README.md", "# App\n")]);
    fake_ssh(&node, &origin, "");
    let tmp = temporary_dir(&node);

    let output = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();

    let stdout = stdout_of_success(&output);
    assert!(
        stdout.starts_with("example.com/acme/app at main "),
        "{stdout}"
    );
    assert_eq!(entries(&tmp), Vec::<String>::new());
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
    let tmp = temporary_dir(&node);
    let cy = node
        .cy("repo")
        .args(["scan", "ssh://git@example.com/acme/app.git"])
        .env("TMPDIR", &tmp)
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
    assert_eq!(entries(&tmp), Vec::<String>::new());
}
