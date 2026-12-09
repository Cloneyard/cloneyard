use common::{Node, stderr_of_failure, stdout_of_success};

mod common;

#[test]
fn rules_show_without_rules_says_so() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    stdout_of_success(&node.cy("project").args(["add", "app"]).output().unwrap());

    let profile = node.cy("rules").arg("show").output().unwrap();
    let project = node
        .cy("rules")
        .args(["show", "--project", "app"])
        .output()
        .unwrap();

    assert_eq!(stdout_of_success(&profile), "no rules\n");
    assert_eq!(stdout_of_success(&project), "no rules\n");
}

#[test]
fn rules_show_names_the_project_or_the_repo_it_does_not_know() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    stdout_of_success(&node.cy("project").args(["add", "app"]).output().unwrap());

    let project = node
        .cy("rules")
        .args(["show", "--project", "crm"])
        .output()
        .unwrap();
    let repo = node
        .cy("rules")
        .args(["show", "--project", "app", "--repo", "web"])
        .output()
        .unwrap();

    assert_eq!(stderr_of_failure(&project), "error: no project crm\n");
    assert_eq!(
        stderr_of_failure(&repo),
        "error: no repo web in project app\n"
    );
}

#[test]
fn rules_show_takes_a_repo_only_with_its_project() {
    let node = Node::new();

    let output = node
        .cy("rules")
        .args(["show", "--repo", "web"])
        .output()
        .unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr
            .contains("the following required arguments were not provided:\n  --project <PROJECT>"),
        "{stderr}"
    );
}
