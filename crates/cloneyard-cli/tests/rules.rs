use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{
    NO_DECISIONS, Node, committed_repo, entries, repo, stderr_of_failure, stdout_of_success,
    wait_until,
};

mod common;

/// An editor in the node's home that runs `body` with `$file` set to its last argument, the file to edit.
fn editor(node: &Node, name: &str, body: &str) -> String {
    let path = node.home.path().join(name);
    fs::write(&path, format!("#!/bin/sh\nfor file; do :; done\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

/// An editor that replaces the file with `text` and a line break.
fn writing(node: &Node, name: &str, text: &str) -> String {
    editor(node, name, &format!("printf '%s\\n' '{text}' > \"$file\""))
}

fn rules_edit(node: &Node, editor: &str, args: &[&str]) -> Output {
    node.cy("rules")
        .arg("edit")
        .args(args)
        .env("EDITOR", editor)
        .output()
        .unwrap()
}

fn rules_show(node: &Node, args: &[&str]) -> Output {
    node.cy("rules").arg("show").args(args).output().unwrap()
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
fn rules_show_without_rules_says_so() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);

    let profile = rules_show(&node, &[]);
    let project = rules_show(&node, &["--project", "app"]);

    assert_eq!(stdout_of_success(&profile), "no rules\n");
    assert_eq!(stdout_of_success(&project), "no rules\n");
}

#[test]
fn rules_show_of_a_repo_puts_its_commands_before_the_rules_and_their_size_first() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);
    let set =
        |args: &[&str]| stdout_of_success(&node.cy("prop").arg("set").args(args).output().unwrap());
    set(&["install", "npm ci", "--project", "app"]);
    set(&["test", "npm test", "--project", "app", "--repo", "web"]);

    let without_rules = rules_show(&node, &["--project", "app", "--repo", "web"]);
    let of_the_project = rules_show(&node, &["--project", "app"]);
    rules_edit(&node, &writing(&node, "profile", "Answer in Polish."), &[]);
    let with_rules = rules_show(&node, &["--project", "app", "--repo", "web"]);

    let commands = "# Commands\n\
                    \n\
                    Cloneyard has these commands for repo web:\n\
                    \n\
                    - install: npm ci\n\
                    - test: npm test\n";
    assert_eq!(
        stdout_of_success(&without_rules),
        format!(
            "{commands}\n{NO_DECISIONS}\n\
             commands    23 tokens\n\
             briefing    23 of 2,000 tokens\n\
             decisions  103 tokens\n"
        )
    );
    assert_eq!(stdout_of_success(&of_the_project), "no rules\n");
    let with_rules = stdout_of_success(&with_rules);
    assert!(
        with_rules.starts_with(&format!("{commands}\n# Rules\n")),
        "{with_rules}"
    );
    assert!(
        with_rules.ends_with(&format!(
            "\n\
             Answer in Polish.\n\
             \n{NO_DECISIONS}\n\
             commands    23 tokens\n\
             profile      5 tokens\n\
             briefing    64 of 2,000 tokens\n\
             decisions  103 tokens\n"
        )),
        "{with_rules}"
    );
}

#[test]
fn rules_show_of_a_scanned_repo_names_the_file_with_its_last_scan_and_its_size() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let web = node.home.path().join("web");
    committed_repo(&web, &[("README.md", "web\n")]);
    stdout_of_success(&node.cy("project").args(["add", "app"]).output().unwrap());
    let added = stdout_of_success(
        &node
            .cy("repo")
            .args(["add", "app"])
            .arg(&web)
            .output()
            .unwrap(),
    );
    let id = added
        .lines()
        .next()
        .and_then(|line| line.strip_suffix(')'))
        .and_then(|line| line.rsplit_once('('))
        .unwrap()
        .1;
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&web)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    let today = Command::new("date").args(["-u", "+%F"]).output().unwrap();

    let shown = rules_show(&node, &["--project", "app", "--repo", "web"]);

    let file = node
        .home
        .path()
        .join(format!("data/cloneyard/briefings/scans/{id}/scan.txt"));
    let section = format!(
        "# Scan\n\
         \n\
         Cloneyard scanned repo web at commit {} on {}. \
         Read {} for its stack, commands, CI, lines of code, licence, history, docs and agent files.\n",
        git(&["rev-parse", "--short=7", "HEAD"]),
        String::from_utf8(today.stdout).unwrap().trim_end(),
        file.display()
    );
    let tokens = section.len().div_ceil(4);
    assert_eq!(
        stdout_of_success(&shown),
        format!(
            "{section}\n{NO_DECISIONS}\n\
             scan       {tokens:>3} tokens\n\
             briefing   {tokens:>3} of 2,000 tokens\n\
             decisions  103 tokens\n"
        )
    );
}

#[test]
fn rules_edit_saves_each_layer_and_rules_show_prints_them_in_order_with_their_sizes() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);
    let profile = writing(&node, "profile", "Answer in Polish.");
    let project = writing(
        &node,
        "project",
        "The API contract between the repos is `docs/api.md` in the backend.",
    );
    let repo = writing(&node, "repo", "Tests: `npm test`.");

    let saved = [
        rules_edit(&node, &profile, &[]),
        rules_edit(&node, &project, &["--project", "app"]),
        rules_edit(&node, &repo, &["--project", "app", "--repo", "web"]),
    ]
    .map(|output| stdout_of_success(&output));
    let shown = rules_show(&node, &["--project", "app", "--repo", "web"]);

    assert_eq!(
        saved,
        [
            "saved the rules of your profile (5 tokens)\n",
            "saved the rules of project app (17 tokens)\n",
            "saved the rules of repo web in project app (5 tokens)\n",
        ]
    );
    assert_eq!(
        stdout_of_success(&shown),
        format!(
            "# Rules\n\
         \n\
         Cloneyard gives you these rules on top of the repo's own instructions. \
         Where two of them disagree, the later section wins.\n\
         \n\
         ## Profile\n\
         \n\
         Answer in Polish.\n\
         \n\
         ## Project app\n\
         \n\
         The API contract between the repos is `docs/api.md` in the backend.\n\
         \n\
         ## Repo web\n\
         \n\
         Tests: `npm test`.\n\
         \n{NO_DECISIONS}\n\
         profile        5 tokens\n\
         project app   17 tokens\n\
         repo web       5 tokens\n\
         briefing      71 of 2,000 tokens\n\
         decisions    103 tokens\n"
        )
    );
    assert_eq!(shown.stderr, b"");
}

#[test]
fn rules_edit_saves_nothing_when_the_editor_leaves_the_text_or_fails() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let files = node.home.path().join("files");
    let unchanged = editor(
        &node,
        "unchanged",
        &format!("echo \"$file\" >> {}", files.display()),
    );
    let failing = editor(
        &node,
        "failing",
        &format!(
            "echo \"$file\" >> {}\necho 'Answer in Polish.' > \"$file\"\nexit 3",
            files.display()
        ),
    );

    let kept = rules_edit(&node, &unchanged, &[]);
    let failed = rules_edit(&node, &failing, &[]);

    assert_eq!(stdout_of_success(&kept), "rules unchanged\n");
    assert_eq!(
        stderr_of_failure(&failed),
        format!("error: {failing} ended with exit status: 3, so the rules are not saved\n")
    );
    assert_eq!(stdout_of_success(&rules_show(&node, &[])), "no rules\n");
    let files = fs::read_to_string(files).unwrap();
    let files: Vec<&Path> = files.lines().map(Path::new).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    for file in files {
        assert_eq!(file.extension(), Some("md".as_ref()), "{}", file.display());
        assert!(!file.exists(), "{} is left behind", file.display());
    }
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn rules_edit_opens_a_file_in_a_private_directory_in_the_data_dir_and_not_the_temporary_one() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let tmp = node.home.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    let seen = node.home.path().join("seen");
    let looking = editor(
        &node,
        "looking",
        &format!(
            "dir=$(dirname \"$file\")\n\
             touch \"$dir/.rules.md.swp\"\n\
             {{ ls -A \"$TMPDIR\"; stat -c %a \"$dir\"; dirname \"$dir\"; }} > '{}'",
            seen.display()
        ),
    );

    let output = node
        .cy("rules")
        .arg("edit")
        .env("EDITOR", looking)
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();

    assert_eq!(stdout_of_success(&output), "rules unchanged\n");
    assert_eq!(
        fs::read_to_string(seen).unwrap(),
        format!("700\n{}\n", node.work().display())
    );
    assert_eq!(entries(&tmp), Vec::<String>::new());
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn rules_edit_saves_nothing_and_removes_the_file_when_ctrl_c_ends_the_editor() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let started = node.home.path().join("editor-started");
    let waiting = editor(
        &node,
        "waiting",
        &format!(
            "echo 'Answer in Polish.' > \"$file\"\ntouch '{}'\nexec sleep 30",
            started.display()
        ),
    );
    let cy = node
        .cy("rules")
        .arg("edit")
        .env("EDITOR", &waiting)
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the editor to start", || started.exists());

    let group = format!("-{}", cy.id());
    let kill = Command::new("kill")
        .args(["-INT", "--", &group])
        .status()
        .unwrap();
    let output = cy.wait_with_output().unwrap();

    assert!(kill.success());
    let stderr = stderr_of_failure(&output);
    assert!(
        stderr.starts_with(&format!("error: {waiting} ended with ")),
        "{stderr}"
    );
    assert!(
        stderr.ends_with(", so the rules are not saved\n"),
        "{stderr}"
    );
    assert_eq!(stdout_of_success(&rules_show(&node, &[])), "no rules\n");
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn rules_edit_saves_the_rules_when_the_daemon_restarts_under_the_editor() {
    let node = Node::new();
    let daemon = node.start_daemon();
    let started = node.home.path().join("editor-started");
    let go = node.home.path().join("go");
    let waiting = editor(
        &node,
        "waiting",
        &format!(
            "touch '{}'\nuntil [ -e '{}' ]; do sleep 0.01; done\necho 'Answer in Polish.' >> \"$file\"",
            started.display(),
            go.display()
        ),
    );
    let cy = node
        .cy("rules")
        .arg("edit")
        .env("EDITOR", &waiting)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the editor to start", || started.exists());

    daemon.terminate();
    let _daemon = node.start_daemon();
    let kept = entries(&node.work()).len();
    fs::write(&go, "").unwrap();
    let output = cy.wait_with_output().unwrap();

    assert_eq!(kept, 1);
    assert_eq!(
        stdout_of_success(&output),
        "saved the rules of your profile (5 tokens)\n"
    );
    assert_eq!(entries(&node.work()), Vec::<String>::new());
}

#[test]
fn rules_edit_opens_the_rules_as_they_are() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let copy = node.home.path().join("copy.md");
    stdout_of_success(&rules_edit(
        &node,
        &writing(&node, "first", "Answer in Polish."),
        &[],
    ));
    let copying = editor(
        &node,
        "copying",
        &format!("cp \"$file\" {}", copy.display()),
    );

    let output = rules_edit(&node, &copying, &[]);

    assert_eq!(stdout_of_success(&output), "rules unchanged\n");
    assert_eq!(fs::read_to_string(copy).unwrap(), "Answer in Polish.\n");
}

#[test]
fn rules_edit_runs_visual_with_its_arguments_before_editor() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let visual = writing(&node, "visual", "From VISUAL.");
    let editor = writing(&node, "editor", "From EDITOR.");

    let output = node
        .cy("rules")
        .arg("edit")
        .env("VISUAL", format!("{visual} --wait"))
        .env("EDITOR", editor)
        .output()
        .unwrap();

    stdout_of_success(&output);
    assert!(
        stdout_of_success(&rules_show(&node, &[])).contains("\n## Profile\n\nFrom VISUAL.\n"),
        "{output:?}"
    );
}

#[test]
fn rules_edit_and_rules_show_warn_over_the_budget_and_still_succeed() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let long = editor(
        &node,
        "long",
        "head -c 8100 /dev/zero | tr '\\0' a > \"$file\"",
    );

    let edited = rules_edit(&node, &long, &[]);
    let shown = rules_show(&node, &[]);

    let warning = "warning: the briefing has 2,062 tokens, over its budget of 2,000; \
                   clones still get all of it\n";
    assert_eq!(
        stdout_of_success(&edited),
        "saved the rules of your profile (2,026 tokens)\n"
    );
    assert_eq!(String::from_utf8(edited.stderr).unwrap(), warning);
    assert!(
        stdout_of_success(&shown).ends_with("briefing  2,062 of 2,000 tokens\n"),
        "{shown:?}"
    );
    assert_eq!(String::from_utf8(shown.stderr).unwrap(), warning);
}

#[test]
fn rules_edit_and_rules_show_name_the_project_or_the_repo_they_do_not_know() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    add_app(&node);
    let never = editor(&node, "never", "exit 9");

    let outputs = [
        rules_show(&node, &["--project", "crm"]),
        rules_show(&node, &["--project", "app", "--repo", "api"]),
        rules_edit(&node, &never, &["--project", "crm"]),
        rules_edit(&node, &never, &["--project", "app", "--repo", "api"]),
    ];

    assert_eq!(
        outputs.map(|output| stderr_of_failure(&output)),
        [
            "error: no project crm\n",
            "error: no repo api in project app\n",
            "error: no project crm\n",
            "error: no repo api in project app\n",
        ]
    );
}

#[test]
fn rules_show_and_rules_edit_take_a_repo_only_with_its_project() {
    let node = Node::new();

    for subcommand in ["show", "edit"] {
        let output = node
            .cy("rules")
            .args([subcommand, "--repo", "web"])
            .output()
            .unwrap();

        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains(
                "the following required arguments were not provided:\n  --project <PROJECT>"
            ),
            "{stderr}"
        );
    }
}
