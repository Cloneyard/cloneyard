use std::fs::{self, File};
use std::io::{self, PipeWriter, Write as _};
use std::os::fd::AsFd as _;
use std::path::PathBuf;
use std::process::Output;

use common::{Node, committed_repo, project_add, stderr_of_failure, stdout_of_success};

mod common;

/// The end of a pipe that nobody reads.
fn closed() -> PipeWriter {
    io::pipe().unwrap().1
}

fn full() -> File {
    File::options().write(true).open("/dev/full").unwrap()
}

/// A repo `app` whose scan proposes how to install and its branch.
fn app(node: &Node) -> PathBuf {
    let path = node.home.path().join("app");
    committed_repo(&path, &[("package.json", "{}")]);
    fs::canonicalize(path).unwrap()
}

fn properties_set(node: &Node) -> usize {
    let output = node
        .cy("prop")
        .args(["show", "--project", "app", "--repo", "app"])
        .output()
        .unwrap();
    stdout_of_success(&output).matches("  repo app\n").count()
}

fn assert_silent_success(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn a_command_whose_output_nobody_reads_ends_its_work_in_silence() {
    let node = Node::new();
    let _daemon = node.start_daemon();

    let output = node
        .cy("project")
        .arg("add")
        .arg(app(&node))
        .arg("--yes")
        .stdout(closed())
        .output()
        .unwrap();

    assert_silent_success(&output);
    assert_eq!(properties_set(&node), 2);
}

#[test]
fn a_question_that_nobody_reads_takes_no_answer() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    let (mut pty, pts) = pty_process::blocking::open().unwrap();
    pty.write_all(b"\n\n").unwrap();

    let output = node
        .cy("project")
        .arg("add")
        .arg(app(&node))
        .stdin(pts.as_fd().try_clone_to_owned().unwrap())
        .stdout(closed())
        .output()
        .unwrap();

    assert_silent_success(&output);
    assert_eq!(properties_set(&node), 0);
}

#[test]
fn output_that_cannot_be_written_is_an_error() {
    let node = Node::new();
    let _daemon = node.start_daemon();
    stdout_of_success(&project_add(&node, &app(&node)));

    let output = node.cy("projects").stdout(full()).output().unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: cannot write to stdout: No space left on device (os error 28)\n"
    );
}

#[test]
fn an_error_that_cannot_be_written_still_fails_the_command() {
    let node = Node::new();

    let closed = node.cy("projects").stderr(closed()).output().unwrap();
    let full = node.cy("projects").stderr(full()).output().unwrap();

    assert_eq!(
        [closed, full].map(|output| output.status.code()),
        [Some(1); 2]
    );
}
