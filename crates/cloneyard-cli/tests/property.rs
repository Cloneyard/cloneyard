use std::process::Output;

use common::{
    Daemon, LOG_IN, Node, account_add, fake_claude, repo, stderr_of_failure, stdout_of_success,
};

mod common;

/// A node with project `app`, its repo `web` and accounts `personal` and `work`, and its daemon.
fn node_with_app() -> (Node, Daemon) {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let daemon = node.start_daemon();
    let web = repo(&node.home.path().join("web"));
    let output = node
        .cy("project")
        .arg("add")
        .arg(&web)
        .args(["--name", "app"])
        .output()
        .unwrap();
    stdout_of_success(&output);
    for name in ["personal", "work"] {
        stdout_of_success(&account_add(&node, name).output().unwrap());
    }
    (node, daemon)
}

fn prop(node: &Node, args: &[&str]) -> Output {
    node.cy("prop").args(args).output().unwrap()
}

#[test]
fn prop_set_sets_a_property_of_each_layer_and_prints_its_line() {
    let (node, _daemon) = node_with_app();

    let lines = [
        prop(&node, &["set", "account", "personal"]),
        prop(&node, &["set", "install", "npm ci", "--project", "app"]),
        prop(
            &node,
            &[
                "set",
                "test",
                "cargo test",
                "--project",
                "app",
                "--repo",
                "web",
            ],
        ),
        prop(&node, &["set", "test", "npm test", "--project", "app"]),
    ]
    .map(|output| stdout_of_success(&output));

    assert_eq!(
        lines,
        [
            "account = personal (profile)\n",
            "install = npm ci (project app)\n",
            "test = cargo test (repo web)\n",
            "test = npm test (project app)\n",
        ]
    );
}

#[test]
fn prop_set_takes_every_value_of_a_list_and_one_of_any_other_key() {
    let (node, _daemon) = node_with_app();

    let one = prop(
        &node,
        &["set", "allowed-accounts", "work", "--project", "app"],
    );
    let two = prop(
        &node,
        &[
            "set",
            "allowed-accounts",
            "personal",
            "work",
            "personal",
            "--project",
            "app",
        ],
    );
    let split = prop(&node, &["set", "test", "cargo", "test"]);

    assert_eq!(
        stdout_of_success(&one),
        "allowed-accounts = work (project app)\n"
    );
    assert_eq!(
        stdout_of_success(&two),
        "allowed-accounts = personal, work (project app)\n"
    );
    assert_eq!(
        stderr_of_failure(&split),
        "error: test takes a command on one line\n"
    );
}

#[test]
fn prop_set_refuses_an_unknown_key_a_wrong_value_and_a_layer_that_cannot_set_the_key() {
    let (node, _daemon) = node_with_app();

    let errors = [
        prop(&node, &["set", "tset", "x"]),
        prop(&node, &["set", "branch", "a..b"]),
        prop(&node, &["set", "test", "make\nmake check"]),
        prop(&node, &["set", "attribution", "false"]),
        prop(
            &node,
            &[
                "set",
                "allowed-accounts",
                "work",
                "--project",
                "app",
                "--repo",
                "web",
            ],
        ),
        prop(
            &node,
            &[
                "set",
                "account",
                "work",
                "--project",
                "app",
                "--repo",
                "web",
            ],
        ),
    ]
    .map(|output| stderr_of_failure(&output));

    assert_eq!(
        errors,
        [
            "error: no property tset; the properties are install, test, lint, build, branch, account, allowed-accounts, attribution\n",
            "error: branch takes the name of a branch, such as main or origin/main\n",
            "error: test takes a command on one line\n",
            "error: attribution takes on or off\n",
            "error: allowed-accounts can't be set on a repo, only on a project\n",
            "error: account can't be set on a repo, only on your profile or a project\n",
        ]
    );
}

#[test]
fn prop_set_names_the_account_project_or_repo_it_does_not_know() {
    let (node, _daemon) = node_with_app();

    let errors = [
        prop(&node, &["set", "account", "other"]),
        prop(
            &node,
            &[
                "set",
                "allowed-accounts",
                "work",
                "other",
                "--project",
                "app",
            ],
        ),
        prop(&node, &["set", "test", "npm test", "--project", "crm"]),
        prop(
            &node,
            &[
                "set",
                "test",
                "npm test",
                "--project",
                "app",
                "--repo",
                "api",
            ],
        ),
    ]
    .map(|output| stderr_of_failure(&output));

    assert_eq!(
        errors,
        [
            "error: no account other\n",
            "error: no account other\n",
            "error: no project crm\n",
            "error: no repo api in project app\n",
        ]
    );
}

#[test]
fn prop_show_prints_every_property_with_its_value_and_layer_over_the_layers_asked_for() {
    let (node, _daemon) = node_with_app();
    for args in [
        &["set", "account", "personal"][..],
        &["set", "test", "make test"],
        &["set", "attribution", "off"],
        &[
            "set",
            "attribution",
            "on",
            "--project",
            "app",
            "--repo",
            "web",
        ],
        &["set", "install", "npm ci", "--project", "app"],
        &["set", "branch", "main", "--project", "app"],
        &[
            "set",
            "allowed-accounts",
            "personal",
            "work",
            "--project",
            "app",
        ],
        &[
            "set",
            "test",
            "cargo test",
            "--project",
            "app",
            "--repo",
            "web",
        ],
    ] {
        stdout_of_success(&prop(&node, args));
    }

    let profile = prop(&node, &["show"]);
    let repo = prop(&node, &["show", "--project", "app", "--repo", "web"]);

    assert_eq!(
        stdout_of_success(&profile),
        "install           -\n\
         test              make test  profile\n\
         lint              -\n\
         build             -\n\
         branch            -\n\
         account           personal   profile\n\
         allowed-accounts  -\n\
         attribution       off        profile\n"
    );
    assert_eq!(
        stdout_of_success(&repo),
        "install           npm ci          project app\n\
         test              cargo test      repo web\n\
         lint              -\n\
         build             -\n\
         branch            main            project app\n\
         account           personal        profile\n\
         allowed-accounts  personal, work  project app\n\
         attribution       on              repo web\n"
    );
}

#[test]
fn prop_show_names_the_project_or_the_repo_it_does_not_know() {
    let (node, _daemon) = node_with_app();

    let errors = [
        prop(&node, &["show", "--project", "crm"]),
        prop(&node, &["show", "--project", "app", "--repo", "api"]),
    ]
    .map(|output| stderr_of_failure(&output));

    assert_eq!(
        errors,
        [
            "error: no project crm\n",
            "error: no repo api in project app\n",
        ]
    );
}

#[test]
fn prop_unset_prints_what_the_key_falls_back_to_layer_by_layer() {
    let (node, _daemon) = node_with_app();
    for args in [
        &["set", "test", "make test"][..],
        &["set", "test", "npm test", "--project", "app"],
        &[
            "set",
            "test",
            "cargo test",
            "--project",
            "app",
            "--repo",
            "web",
        ],
    ] {
        stdout_of_success(&prop(&node, args));
    }

    let lines = [
        prop(
            &node,
            &["unset", "test", "--project", "app", "--repo", "web"],
        ),
        prop(
            &node,
            &["unset", "test", "--project", "app", "--repo", "web"],
        ),
        prop(&node, &["unset", "test", "--project", "app"]),
        prop(&node, &["unset", "test"]),
    ]
    .map(|output| stdout_of_success(&output));
    let shown = prop(&node, &["show", "--project", "app", "--repo", "web"]);

    assert_eq!(
        lines,
        [
            "test = npm test (project app)\n",
            "test = npm test (project app)\n",
            "test = make test (profile)\n",
            "test is not set\n",
        ]
    );
    assert!(
        stdout_of_success(&shown).contains("\ntest              -\n"),
        "{shown:?}"
    );
}

#[test]
fn prop_unset_names_the_key_project_or_repo_it_does_not_know() {
    let (node, _daemon) = node_with_app();

    let errors = [
        prop(&node, &["unset", "tset"]),
        prop(&node, &["unset", "test", "--project", "crm"]),
        prop(
            &node,
            &["unset", "test", "--project", "app", "--repo", "api"],
        ),
    ]
    .map(|output| stderr_of_failure(&output));

    assert_eq!(
        errors,
        [
            "error: no property tset; the properties are install, test, lint, build, branch, account, allowed-accounts, attribution\n",
            "error: no project crm\n",
            "error: no repo api in project app\n",
        ]
    );
}

#[test]
fn prop_commands_take_a_repo_only_with_its_project_and_set_needs_a_value() {
    let node = Node::new();

    let set_without_project = prop(&node, &["set", "test", "npm test", "--repo", "web"]);
    let show_without_project = prop(&node, &["show", "--repo", "web"]);
    let unset_without_project = prop(&node, &["unset", "test", "--repo", "web"]);
    let without_value = prop(&node, &["set", "test"]);

    for (output, missing) in [
        (set_without_project, "--project <PROJECT>"),
        (show_without_project, "--project <PROJECT>"),
        (unset_without_project, "--project <PROJECT>"),
        (without_value, "<VALUES>..."),
    ] {
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "the following required arguments were not provided:\n  {missing}"
            )),
            "{stderr}"
        );
    }
}
