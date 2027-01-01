use std::fs;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::process::{Output, Stdio};

use common::{Node, add_crm, entries, stderr_of_failure, stdout_of_success};

mod common;

const QUESTION: &str = "y removes it, anything else keeps it: ";

fn cy(node: &Node, args: &[&str]) -> Output {
    node.cy(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn ok(node: &Node, args: &[&str]) -> String {
    stdout_of_success(&cy(node, args))
}

/// Runs `cy` with `args` in a terminal in which `typed` was typed.
fn typing(node: &Node, args: &[&str], typed: &[u8]) -> Output {
    let (mut pty, pts) = pty_process::blocking::open().unwrap();
    pty.write_all(typed).unwrap();
    node.cy(args[0])
        .args(&args[1..])
        .stdin(pts.as_fd().try_clone_to_owned().unwrap())
        .output()
        .unwrap()
}

/// Gives project `crm`, or `repo` of it, a property and a decision.
fn settle(node: &Node, repo: Option<&str>) {
    let scope = |args: &[&str]| -> Vec<String> {
        let repo = repo.iter().flat_map(|repo| ["--repo", repo]);
        let args = args.iter().copied().chain(["--project", "crm"]).chain(repo);
        args.map(str::to_owned).collect()
    };
    for args in [
        scope(&["prop", "set", "test", "make test"]),
        scope(&["decision", "add", "Exports are CSV files."]),
    ] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        ok(node, &args);
    }
}

#[test]
fn repo_rm_tells_what_goes_and_only_a_y_removes_it() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let (backend, _) = add_crm(&node);
    settle(&node, Some("crm-backend"));
    let projects = ok(&node, &["projects"]);
    let files = entries(&backend);
    let rm = ["repo", "rm", "crm", "crm-backend"];
    let told = "repo crm-backend of project crm\n\
                goes for good: 1 property, 1 decision, 1 scan\n";

    let no = stdout_of_success(&typing(&node, &rm, b"n\n"));
    let ended = stdout_of_success(&typing(&node, &rm, b"\x04"));
    let kept = ok(&node, &["projects"]);
    let yes = stdout_of_success(&typing(&node, &rm, b"y\n"));

    let kept_it = "kept repo crm-backend of project crm\n";
    assert_eq!(no, format!("{told}{QUESTION}{kept_it}"));
    assert_eq!(ended, format!("{told}{QUESTION}\n{kept_it}"));
    assert_eq!(kept, projects);
    assert_eq!(
        yes,
        format!("{told}{QUESTION}removed repo crm-backend of project crm\n")
    );
    let left = ok(&node, &["projects"]);
    assert_eq!(left.lines().count(), 1);
    assert!(left.starts_with("crm  crm-frontend  "), "{left}");
    assert_eq!(entries(&backend), files);
}

#[test]
fn repo_rm_without_a_terminal_needs_yes_and_the_repo_can_be_added_again() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let (backend, _) = add_crm(&node);
    settle(&node, Some("crm-backend"));
    let projects = ok(&node, &["projects"]);
    let rm = ["repo", "rm", "crm", "crm-backend"];

    let told = cy(&node, &rm);
    let kept = ok(&node, &["projects"]);
    let removed = ok(&node, &[&rm[..], &["--yes"]].concat());
    let again = cy(&node, &rm);
    let added = ok(&node, &["repo", "add", "crm", backend.to_str().unwrap()]);

    assert_eq!(
        stderr_of_failure(&told),
        "error: only a terminal or --yes removes repo crm-backend of project crm\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&told.stdout),
        "repo crm-backend of project crm\ngoes for good: 1 property, 1 decision, 1 scan\n"
    );
    assert_eq!(kept, projects);
    assert_eq!(removed, "removed repo crm-backend of project crm\n");
    assert_eq!(
        stderr_of_failure(&again),
        "error: no repo crm-backend in project crm\n"
    );
    assert!(
        added.starts_with("added repo crm-backend to project crm ("),
        "{added}"
    );
    assert_eq!(ok(&node, &["projects"]), projects);
    let decisions = ok(&node, &["decisions", "--project", "crm", "--all"]);
    assert!(!decisions.contains("CSV"), "{decisions}");
}

#[test]
fn a_repo_whose_directory_is_gone_is_removed_as_any_other() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let (backend, _) = add_crm(&node);
    fs::remove_dir_all(backend).unwrap();

    let removed = ok(&node, &["repo", "rm", "crm", "crm-backend", "--yes"]);

    assert_eq!(removed, "removed repo crm-backend of project crm\n");
}

#[test]
fn project_rm_asks_and_takes_the_repos_along_and_their_names_and_paths_are_free_again() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let (backend, frontend) = add_crm(&node);
    settle(&node, None);
    settle(&node, Some("crm-backend"));
    let projects = ok(&node, &["projects"]);
    let rm = ["project", "rm", "crm"];
    let told = "project crm with repos crm-backend, crm-frontend\n\
                goes for good: 2 properties, 2 decisions, 2 scans\n";

    let no = stdout_of_success(&typing(&node, &rm, b"no\n"));
    let without_a_terminal = cy(&node, &rm);
    let kept = ok(&node, &["projects"]);
    let yes = stdout_of_success(&typing(&node, &rm, b"y\n"));

    assert_eq!(no, format!("{told}{QUESTION}kept project crm\n"));
    assert_eq!(
        (
            String::from_utf8_lossy(&without_a_terminal.stdout).as_ref(),
            stderr_of_failure(&without_a_terminal).as_str()
        ),
        (
            told,
            "error: only a terminal or --yes removes project crm\n"
        )
    );
    assert_eq!(kept, projects);
    assert_eq!(yes, format!("{told}{QUESTION}removed project crm\n"));
    assert_eq!(ok(&node, &["projects"]), "");
    assert_eq!(
        stderr_of_failure(&cy(&node, &rm)),
        "error: no project crm\n"
    );
    assert!(backend.exists() && frontend.exists());
    ok(&node, &["project", "add", "crm"]);
    for repo in [&backend, &frontend] {
        ok(&node, &["repo", "add", "crm", repo.to_str().unwrap()]);
    }
    assert_eq!(ok(&node, &["projects"]), projects);
    assert_eq!(
        ok(&node, &[&rm[..], &["--yes"]].concat()),
        "removed project crm\n"
    );
}

#[test]
fn a_project_without_a_repo_goes_with_nothing_more_to_tell() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    ok(&node, &["project", "add", "crm"]);

    let removed = typing(&node, &["project", "rm", "crm"], b"y\n");

    assert_eq!(
        stdout_of_success(&removed),
        format!("project crm\n{QUESTION}removed project crm\n")
    );
}
