use std::fs;
use std::process::{Command, Stdio};

use common::{Node, wait_until};
use serde_json::{Value, json};

mod common;

/// `cy holder` of `sh -c script` on an 80x24 PTY, with its socket, spool and exit file in the node's home.
fn holder(node: &Node, script: &str) -> Command {
    let home = node.home.path();
    fs::create_dir_all(home.join("spool")).unwrap();
    let mut cy = node.cy("holder");
    cy.arg("--socket")
        .arg(home.join("holder.sock"))
        .arg("--spool")
        .arg(home.join("spool"))
        .arg("--exit")
        .arg(home.join("holder.exit"))
        .args(["--cols", "80", "--rows", "24", "--", "sh", "-c", script]);
    cy
}

#[test]
fn cy_holder_writes_each_state_into_the_spool_in_order_and_exits_with_the_programs_code_also_in_its_exit_file()
 {
    let node = Node::new();
    let exit = node.home.path().join("holder.exit");

    let output = holder(
        &node,
        r"printf '\033]7501;state=working:app=claude-code\007\033]7501;state=idle:app=claude-code\007'
exit 3",
    )
    .output()
    .unwrap();

    let spool = node.home.path().join("spool");
    let mut names: Vec<String> = fs::read_dir(&spool)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let states: Vec<Value> = names
        .iter()
        .map(|name| serde_json::from_slice(&fs::read(spool.join(name)).unwrap()).unwrap())
        .collect();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    assert!(
        names
            .iter()
            .all(|name| name.ends_with("-TerminalState.json")),
        "{names:?}"
    );
    assert_eq!(
        states,
        [
            json!({"state": "working", "app": "claude-code"}),
            json!({"state": "idle", "app": "claude-code"}),
        ]
    );
    assert!(!node.home.path().join("holder.sock").exists());
    assert_eq!(fs::read_to_string(&exit).unwrap(), "3\n");
}

#[test]
fn cy_holder_passes_sigterm_to_the_program_and_exits_with_its_code() {
    let node = Node::new();
    let mut child = holder(
        &node,
        r#"trap 'exit 7' TERM; echo > "$HOME/trapped"; while :; do sleep 0.02; done"#,
    )
    .spawn()
    .unwrap();
    let trapped = node.home.path().join("trapped");
    wait_until("the program to trap SIGTERM", || trapped.exists());

    let kill = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();

    assert!(kill.success());
    assert_eq!(child.wait().unwrap().code(), Some(7));
}

#[test]
fn cy_holder_leads_a_session_of_its_own() {
    let node = Node::new();

    let output = holder(&node, r#"cat /proc/$PPID/stat > "$HOME/holder""#)
        .stdout(Stdio::null())
        .status()
        .unwrap();

    let stat = fs::read_to_string(node.home.path().join("holder")).unwrap();
    let pid = stat.split_whitespace().next().unwrap();
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    assert!(output.success(), "{output:?}");
    assert_eq!(
        (fields[2], fields[3]),
        (pid, pid),
        "the group and the session: {stat}"
    );
}

#[test]
fn cy_holder_names_the_socket_it_cannot_listen_on() {
    let node = Node::new();
    let socket = node.home.path().join("missing/holder.sock");

    let output = node
        .cy("holder")
        .arg("--socket")
        .arg(&socket)
        .args(["--spool", "/nonexistent", "--cols", "80", "--rows", "24"])
        .args(["--", "true"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "error: cannot listen on {}: No such file or directory (os error 2)\n",
            socket.display()
        )
    );
}
