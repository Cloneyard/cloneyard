use std::process::Output;

use common::{Node, add_crm, repo, stderr_of_failure, stdout_of_success};

mod common;

fn decision(node: &Node, args: &[&str]) -> Output {
    node.cy("decision").args(args).output().unwrap()
}

fn decisions(node: &Node, args: &[&str]) -> String {
    stdout_of_success(&node.cy("decisions").args(args).output().unwrap())
}

/// The lines without their second column, the day.
fn without_days(lines: &str) -> Vec<String> {
    lines
        .lines()
        .map(|line| {
            let (number, rest) = line.split_once("  ").unwrap();
            let (_, rest) = rest.split_once("  ").unwrap();
            format!("{number}  {rest}")
        })
        .collect()
}

/// Adds project `app` with the repo `web`.
fn add_app(node: &Node) {
    let web = repo(&node.home.path().join("web"));
    let output = node
        .cy("project")
        .arg("add")
        .arg(&web)
        .args(["--name", "app"])
        .output()
        .unwrap();
    stdout_of_success(&output);
}

#[test]
fn decisions_are_added_replaced_and_ended_from_the_terminal_of_a_node_with_one_project() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);

    let before = decisions(&node, &[]);
    let printed = [
        &["add", "Lists page by cursor."][..],
        &["add", "--repo", "web", "Forms check on blur."],
        &["supersede", "d-1", "Lists page by offset."],
        &["reject", "D-2"],
    ]
    .map(|args| stdout_of_success(&decision(&node, args)));

    assert_eq!(before, "no decisions\n");
    assert_eq!(printed, ["D-1\n", "D-2\n", "D-3\n", "rejected D-2\n"]);
    assert_eq!(
        without_days(&decisions(&node, &[])),
        ["D-3  you  Lists page by offset."]
    );
    assert_eq!(
        without_days(&decisions(&node, &["--all"])),
        [
            "D-1  you  superseded  replaced by D-3            Lists page by cursor.",
            "D-2  you  rejected                     repo web  Forms check on blur.",
            "D-3  you  accepted    replaces D-1               Lists page by offset.",
        ]
    );
}

#[test]
fn a_decision_needs_its_project_named_once_the_node_has_several() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);
    add_crm(&node);

    let unnamed = [
        decision(&node, &["add", "Dates are UTC."]),
        decision(&node, &["accept", "D-1"]),
        node.cy("decisions").output().unwrap(),
    ]
    .map(|output| stderr_of_failure(&output));
    let named = decision(&node, &["add", "--project", "crm", "Dates are UTC."]);

    assert_eq!(
        unnamed,
        ["error: this node has several projects, pick one: app, crm\n"; 3]
    );
    assert_eq!(stdout_of_success(&named), "D-1\n");
    assert_eq!(decisions(&node, &["--project", "app"]), "no decisions\n");
    assert_eq!(
        without_days(&decisions(&node, &["--project", "crm"])),
        ["D-1  you  Dates are UTC."]
    );
}

#[test]
fn a_decision_command_that_cannot_be_done_says_why() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);
    stdout_of_success(&decision(&node, &["add", "Lists page by cursor."]));
    stdout_of_success(&decision(
        &node,
        &["supersede", "D-1", "Lists page by offset."],
    ));

    let errors = [
        &["add", "--project", "web", "Dates are UTC."][..],
        &["add", "--repo", "api", "Dates are UTC."],
        &["add", " "],
        &["accept", "D-7"],
        &["accept", "D-2"],
        &["reject", "D-1"],
        &["supersede", "D-1", "Lists don't page."],
    ]
    .map(|args| stderr_of_failure(&decision(&node, args)));

    assert_eq!(
        errors,
        [
            "error: no project web\n",
            "error: no repo api in project app\n",
            "error: a decision needs a text\n",
            "error: no decision D-7 in project app\n",
            "error: decision D-2 is accepted already\n",
            "error: decision D-1 is superseded already, by D-2\n",
            "error: decision D-1 is superseded already, by D-2\n",
        ]
    );
}
