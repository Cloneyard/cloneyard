use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use cloneyard_scan::{FilesMissing, scan};
use tempfile::TempDir;

/// `git` with no config but the repo's own, and a fixed author.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "Ada@example.com")
        .env("GIT_AUTHOR_DATE", "2026-11-05T10:00:00Z")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_DATE", "2026-11-05T10:00:00Z")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// A new repo at `path` with `files` in its first commit.
fn repo(path: &Path, files: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "--quiet", "--initial-branch=main"]);
    commit(path, files, "first");
    fs::canonicalize(path).unwrap()
}

fn commit(path: &Path, files: &[(&str, &str)], message: &str) {
    for (file, content) in files {
        let file = path.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    git(path, &["add", "--all"]);
    git(path, &["commit", "--quiet", "--allow-empty", "-m", message]);
}

/// A script at `path` that creates `marker` when it runs.
fn marker_script(path: &Path, marker: &Path) {
    fs::write(path, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn reads_the_commit_its_branch_and_its_history() {
    let dir = TempDir::new().unwrap();
    let path = repo(&dir.path().join("app"), &[("CLAUDE.md", "# App\n")]);
    fs::create_dir(path.join(".claude")).unwrap();
    fs::write(path.join(".claude/settings.json"), "{}").unwrap();
    fs::write(path.join("AGENTS.md"), "# Agents\n").unwrap();
    let head = git(&path, &["rev-parse", "HEAD"]);

    let scan = scan(&path.join(".claude")).unwrap().unwrap();

    assert_eq!(scan.head.as_deref(), Some(head.trim_end()));
    assert_eq!(scan.branch.as_deref(), Some("main"));
    assert_eq!(
        (scan.history.commits, scan.history.first_commit_at),
        (1, Some(1_793_872_800_000))
    );
    assert_eq!((scan.history.authors, scan.history.shallow), (1, false));
    assert_eq!(scan.agent_files, ["CLAUDE.md"]);
}

#[test]
fn counts_authors_by_their_lowercased_emails_and_dates_from_the_earliest_commit() {
    let dir = TempDir::new().unwrap();
    let path = repo(&dir.path().join("app"), &[]);
    for (email, date) in [
        ("ada@example.com", "2026-11-01T00:00:00Z"),
        ("grace@example.com", "2026-12-01T00:00:00Z"),
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["commit", "--quiet", "--allow-empty", "-m", "more"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Someone")
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_NAME", "Someone")
            .env("GIT_COMMITTER_EMAIL", email)
            .status()
            .unwrap();
        assert!(status.success());
    }

    let history = scan(&path).unwrap().unwrap().history;

    assert_eq!(
        (history.commits, history.authors, history.first_commit_at),
        (3, 2, Some(1_793_491_200_000))
    );
}

#[test]
fn a_repo_without_a_commit_has_no_head_files_or_history() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("empty");
    fs::create_dir(&path).unwrap();
    git(&path, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(path.join("CLAUDE.md"), "# Empty\n").unwrap();

    let scan = scan(&path).unwrap().unwrap();

    assert_eq!(
        (scan.head, scan.branch.as_deref(), scan.history.commits),
        (None, Some("main"), 0)
    );
    assert_eq!(scan.agent_files, Vec::<String>::new());
}

#[test]
fn a_detached_head_has_no_branch() {
    let dir = TempDir::new().unwrap();
    let path = repo(&dir.path().join("app"), &[]);
    git(&path, &["checkout", "--quiet", "--detach"]);

    assert_eq!(scan(&path).unwrap().unwrap().branch, None);
}

#[test]
fn a_shallow_clone_says_so_and_counts_the_commits_it_has() {
    let dir = TempDir::new().unwrap();
    let origin = repo(&dir.path().join("origin"), &[]);
    commit(&origin, &[], "second");
    let url = format!("file://{}", origin.display());
    git(
        dir.path(),
        &["clone", "--quiet", "--depth=1", &url, "shallow"],
    );

    let history = scan(&dir.path().join("shallow")).unwrap().unwrap().history;

    assert_eq!((history.commits, history.shallow), (1, true));
}

#[test]
fn a_symlinked_agent_file_counts_and_one_outside_the_repo_is_never_followed() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("app");
    fs::create_dir(&path).unwrap();
    symlink("AGENTS.md", path.join("CLAUDE.md")).unwrap();
    symlink("/etc", path.join(".claude")).unwrap();
    let path = repo(&path, &[("AGENTS.md", "# Agents\n")]);

    assert_eq!(
        scan(&path).unwrap().unwrap().agent_files,
        ["CLAUDE.md", "AGENTS.md"]
    );
}

#[test]
fn a_core_worktree_elsewhere_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let elsewhere = repo(&dir.path().join("elsewhere"), &[("CLAUDE.md", "")]);
    let path = repo(&dir.path().join("app"), &[("AGENTS.md", "")]);
    git(
        &path,
        &["config", "core.worktree", elsewhere.to_str().unwrap()],
    );

    assert_eq!(scan(&path).unwrap().unwrap().agent_files, ["AGENTS.md"]);
}

#[test]
fn runs_nothing_the_repos_config_names() {
    let dir = TempDir::new().unwrap();
    let path = repo(&dir.path().join("app"), &[("README.md", "# App\n")]);
    let marker = dir.path().join("ran");
    let script = dir.path().join("script");
    marker_script(&script, &marker);
    let hooks = dir.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    for hook in [
        "post-index-change",
        "post-checkout",
        "reference-transaction",
    ] {
        marker_script(&hooks.join(hook), &marker);
    }
    let signed = git(&path, &["cat-file", "commit", "HEAD"]).replacen(
        "\n\n",
        "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n\n",
        1,
    );
    let signed_file = dir.path().join("signed");
    fs::write(&signed_file, signed).unwrap();
    let id = git(
        &path,
        &[
            "hash-object",
            "-t",
            "commit",
            "-w",
            signed_file.to_str().unwrap(),
        ],
    );
    git(&path, &["update-ref", "refs/heads/main", id.trim_end()]);
    for (key, value) in [
        ("core.fsmonitor", script.to_str().unwrap()),
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("log.showSignature", "true"),
        ("gpg.program", script.to_str().unwrap()),
    ] {
        git(&path, &["config", key, value]);
    }

    let scan = scan(&path).unwrap().unwrap();

    assert_eq!(scan.head.as_deref(), Some(id.trim_end()));
    assert!(!marker.exists());
}

#[test]
fn a_partial_clone_without_the_files_of_its_commit_fetches_nothing() {
    let dir = TempDir::new().unwrap();
    let origin = repo(&dir.path().join("origin"), &[("README.md", "# App\n")]);
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", origin.display());
    git(
        dir.path(),
        &[
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--no-checkout",
            &url,
            "partial",
        ],
    );
    let path = dir.path().join("partial");
    let marker = dir.path().join("ran");
    let ssh = dir.path().join("ssh");
    marker_script(&ssh, &marker);
    for (key, value) in [
        ("remote.origin.url", "ssh://git@example.com/acme/app.git"),
        ("core.sshCommand", ssh.to_str().unwrap()),
        ("protocol.ssh.allow", "always"),
    ] {
        git(&path, &["config", key, value]);
    }

    let scanned = scan(&path).unwrap();

    assert_eq!(scanned, Err(FilesMissing));
    assert!(!marker.exists());
}

#[test]
fn names_the_path_outside_a_git_repo() {
    let dir = TempDir::new().unwrap();

    let error = scan(dir.path()).unwrap_err();

    assert!(
        error.to_string().starts_with(&format!(
            "cannot find the git directory of {}: ",
            dir.path().display()
        )),
        "{error}"
    );
}

#[test]
fn reads_the_manifests_of_the_commit_and_not_of_the_working_tree() {
    let dir = TempDir::new().unwrap();
    let path = repo(
        &dir.path().join("app"),
        &[("Cargo.toml", "[dependencies]\ntokio = \"1\"\n")],
    );
    fs::write(path.join("Cargo.toml"), "[dependencies]\nserde = \"1\"\n").unwrap();
    fs::write(path.join("go.mod"), "module app\n").unwrap();

    let stack = scan(&path).unwrap().unwrap().stack;

    let [manifest] = stack.items.as_slice() else {
        panic!("{stack:?}");
    };
    assert_eq!(
        (
            manifest.path.as_str(),
            manifest.dependencies.items.as_slice()
        ),
        ("Cargo.toml", ["tokio".to_owned()].as_slice())
    );
}

#[test]
fn never_reads_a_symlinked_manifest_or_one_over_a_mebibyte() {
    let dir = TempDir::new().unwrap();
    let outside = dir.path().join("Cargo.toml");
    fs::write(&outside, "[dependencies]\nsecret = \"1\"\n").unwrap();
    let path = dir.path().join("app");
    fs::create_dir_all(path.join("web")).unwrap();
    symlink(&outside, path.join("Cargo.toml")).unwrap();
    let large = format!(
        "{{\"dependencies\": {{\"react\": \"19\"}}, \"padding\": \"{}\"}}",
        "a".repeat(1024 * 1024)
    );
    let path = repo(&path, &[("web/package.json", &large)]);

    let stack = scan(&path).unwrap().unwrap().stack;

    let [manifest] = stack.items.as_slice() else {
        panic!("{stack:?}");
    };
    assert_eq!(manifest.path, "web/package.json");
    assert_eq!(manifest.dependencies.items, Vec::<String>::new());
}

#[test]
fn finds_the_commands_without_running_a_target_or_script() {
    let dir = TempDir::new().unwrap();
    let ran = dir.path().join("ran");
    let ran = ran.to_str().unwrap();
    let makefile = format!("NOW := $(shell touch {ran}-shell)\ntest:\n\ttouch {ran}-make\n");
    let package =
        format!(r#"{{"scripts": {{"preinstall": "touch {ran}-npm", "lint": "touch {ran}-npm"}}}}"#);
    let path = repo(
        &dir.path().join("app"),
        &[("Makefile", &makefile), ("package.json", &package)],
    );

    let commands: Vec<String> = scan(&path)
        .unwrap()
        .unwrap()
        .commands
        .items
        .into_iter()
        .map(|command| command.command)
        .collect();

    assert_eq!(commands, ["make test", "npm install", "npm run lint"]);
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["app"]);
}
