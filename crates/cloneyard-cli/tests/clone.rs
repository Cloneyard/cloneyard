use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Resource, Rlimit, prlimit};
use rustix::termios::{LocalModes, ttyname};

use common::{
    Daemon, LOG_IN, NO_DECISIONS, NODE_TOML, Node, account_add, account_login, add_crm, bin_path,
    claude_dir, entries, fake_claude, log_in_as, project_add, stderr_of_failure, stdout_of_success,
    wait_until,
};

mod common;

/// Records what `claude` got in `clones/<session id>/` in its account's directory, which it can write, then starts its session.
const RECORD: &str = r#"out="$CLAUDE_CONFIG_DIR/clones/$session"
mkdir -p "$out"
printf '%s\n' "$@" > "$out/args"
printf '%s' "$CLAUDE_CONFIG_DIR" > "$out/config-dir"
printf '%s' "${ANTHROPIC_API_KEY-unset}" > "$out/api-key"
printf '%s' "${CLONEYARD_SPOOL-unset}" > "$out/spool"
env > "$out/env"
pwd > "$out/cwd"
git branch --show-current > "$out/branch"
echo $$ > "$out/pid"
IFS= read -r prompt
printf '%s\n' "$prompt" > "$out/prompt"
printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session""#;

/// Records the file that `--append-system-prompt-file` names as `briefing-path`, what it holds as `briefing-<pid>` and why the clone can't append to it as `briefing-write-error`.
const BRIEFING: &str = r#"briefing=
previous=
for arg in "$@"; do
    [ "$previous" = "--append-system-prompt-file" ] && briefing="$arg"
    previous="$arg"
done
out="$CLAUDE_CONFIG_DIR/clones/$session"
mkdir -p "$out"
cat "$briefing" > "$out/briefing-$$"
{ echo planted >> "$briefing"; } 2> "$out/briefing-write-error"
printf '%s' "$briefing" > "$out/briefing-path""#;

/// Copies the scan file that the briefing names, as the clone reads it, to `scan-<pid>`, and tries to write it; after [`BRIEFING`].
const SCAN: &str = r#"scan=$(sed -n 's/^.* Read \(.*\) for its stack.*$/\1/p' "$briefing")
cat "$scan" > "$out/scan-$$" 2>&1
{ echo planted >> "$scan"; } 2> "$out/scan-write-error-$$""#;

/// `try <path>` says in `devices` whether the clone can open `path` to read and write.
const TRY: &str = r#"try() {
    if error=$({ true <> "$1"; } 2>&1); then error=ok; fi
    echo "$1: ${error##*: }" >> "$out/devices"
}"#;

/// Reads each path in `$HOME/paths` and says in `read` what it holds or why the clone can't.
const READ_PATHS: &str = r#"while IFS= read -r path; do
    held=$(cat "$path" 2>&1)
    echo "$path: ${held##*: }"
done < "$HOME/paths" > "$out/read""#;

const WAIT_FOR_GO: &str = r#"while [ ! -e "$HOME/go" ]; do sleep 0.02; done"#;

/// `hook <event> <fields>` runs `cy hook` as Claude Code does, with the session id and `fields` in the JSON on stdin.
const HOOK: &str =
    r#"hook() { printf '{"session_id":"%s"%s}' "$session" "$2" | "$CY" hook "$1"; }"#;

/// Ends the turn with an answer, then waits for the end of stdin as a headless `claude` does, in `wait`, as a shell that gets a SIGTERM while it starts a `cat` to wait for would miss it.
const ANSWER: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"pong"}'
exec 3<&0
cat <&3 > /dev/null &
wait"#;

/// Ends the session on SIGTERM with a `SessionEnd` hook, as Claude Code does; after [`HOOK`].
const END_SESSION: &str = "trap 'hook SessionEnd; exit 143' TERM";

/// In the turn that writes a handoff, records what it got as session `handoff` and why it can't read the repo, waits while `$HOME/hold-handoff` is there and answers with `$HOME/handoff`; in the turn that looks for decisions the same with `search`, which finds none without a `$HOME/search`; before the rest of a body.
const HAND_OFF: &str = r#"case " $* " in
*" --json-schema "*)
    turn=handoff
    case "$*" in *'"decisions":{'*) turn=search ;; esac
    out="$CLAUDE_CONFIG_DIR/clones/$turn"
    mkdir -p "$out"
    echo $$ > "$out/pid"
    printf '%s\n' "$@" > "$out/args"
    env > "$out/env"
    pwd > "$out/cwd"
    cat "$HOME/app/README.md" 2> "$out/read-error"
    cat > "$out/input"
    while [ -e "$HOME/hold-$turn" ]; do sleep 0.02; done
    if [ "$turn" = search ] && [ ! -e "$HOME/search" ]; then
        echo '{"type":"result","structured_output":{"decisions":[]}}'
    else
        cat "$HOME/$turn"
    fi
    exit
    ;;
esac"#;

/// Records its arguments, pid and directory, then answers every message on stdin with a `UserPromptSubmit` and a `Stop` hook and a result, until stdin ends.
const ANSWER_EACH: &str = r#"out="$CLAUDE_CONFIG_DIR/clones/$session"
mkdir -p "$out"
printf '%s\n' "$@" > "$out/args"
echo $$ >> "$out/pids"
pwd > "$out/cwd"
while IFS= read -r message; do
    printf '%s\n' "$message" >> "$out/messages"
    printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session"
    hook UserPromptSubmit
    hook Stop
    echo '{"type":"result","subtype":"success","is_error":false,"result":"pong"}'
done"#;

/// Keeps the account's `.claude.json` as this process found it at its start, as `config-<pid>`.
const CONFIG_AT_START: &str = r#"mkdir -p "$CLAUDE_CONFIG_DIR/clones/$session"
cp "$CLAUDE_CONFIG_DIR/.claude.json" "$CLAUDE_CONFIG_DIR/clones/$session/config-$$""#;

/// Sends one `api_request` of the session, with the account's e-mail, to the endpoint and with the token that Claude Code would take from its variables, and records the endpoint.
const SEND_TELEMETRY: &str = r#"printf '%s' "$OTEL_EXPORTER_OTLP_LOGS_ENDPOINT" > "$out/endpoint"
token="${OTEL_EXPORTER_OTLP_HEADERS#Authorization=Bearer }"
curl --silent --show-error --fail --header "Authorization: Bearer $token" \
    --header 'Content-Type: application/json' --data-binary @- \
    "$OTEL_EXPORTER_OTLP_LOGS_ENDPOINT" > "$out/telemetry" 2>&1 <<JSON
{"resourceLogs": [{"scopeLogs": [{"logRecords": [{
    "timeUnixNano": "1795674808269000000",
    "body": {"stringValue": "claude_code.api_request"},
    "attributes": [
        {"key": "event.name", "value": {"stringValue": "api_request"}},
        {"key": "session.id", "value": {"stringValue": "$session"}},
        {"key": "user.email", "value": {"stringValue": "ada@example.com"}},
        {"key": "request_id", "value": {"stringValue": "req_011"}},
        {"key": "input_tokens", "value": {"intValue": 2}},
        {"key": "output_tokens", "value": {"intValue": 10}},
        {"key": "cache_read_tokens", "value": {"intValue": 4848}},
        {"key": "cache_creation_tokens", "value": {"intValue": 29335}},
        {"key": "cost_usd_micros", "value": {"intValue": 6704}}
    ]
}]}]}]}
JSON"#;

/// `tool_call <id> <tool> <input> <time> <decision> [<success> <bytes>]` runs the call's `PreToolUse` hook and adds its `tool_decision`, and its `tool_result` when it ran, to the records that `send_tools` posts as Claude Code would.
const TOOL_CALLS: &str = r#"now=$(date +%s%N)
two_days_ago=$(( $(date +%s) - 172800 ))000000000
records=
attribute() { printf ',{"key":"%s","value":{"stringValue":"%s"}}' "$1" "$2"; }
record() {
    printf '%s{"timeUnixNano":"%s","attributes":[{"key":"event.name","value":{"stringValue":"%s"}}%s%s%s%s]}' \
        "${records:+,}" "$1" "$2" "$(attribute session.id "$session")" "$(attribute tool_use_id "$3")" \
        "$(attribute tool_name "$4")" "$5"
}
tool_call() {
    hook PreToolUse ",\"tool_name\":\"$2\",\"tool_use_id\":\"$1\",\"tool_input\":$3"
    records="$records$(record "$4" tool_decision "$1" "$2" "$(attribute decision "$5")")"
    if [ -n "$6" ]; then
        records="$records$(record "$4" tool_result "$1" "$2" "$(attribute success "$6")$(attribute tool_result_size_bytes "$7")")"
    fi
}
send_tools() {
    token="${OTEL_EXPORTER_OTLP_HEADERS#Authorization=Bearer }"
    printf '{"resourceLogs":[{"scopeLogs":[{"logRecords":[%s]}]}]}' "$records" |
        curl --silent --show-error --fail --header "Authorization: Bearer $token" \
            --header 'Content-Type: application/json' --data-binary @- \
            "$OTEL_EXPORTER_OTLP_LOGS_ENDPOINT" > "$out/telemetry" 2>&1
}"#;

/// The calls of the clone with prompt `first` and of the one with prompt `second`, which the expected lines of `cy usage tools` count by hand.
const FIRST_AND_SECOND_CALLS: &str = r#"case "$prompt" in
*'"first"'*)
    tool_call toolu_1 Bash '{"command":"gh api repos/a/b"}' "$now" accept false 400
    tool_call toolu_2 Read "{\"file_path\":\"$PWD/README.md\"}" "$now" accept true 4000
    tool_call toolu_3 Bash '{"command":"gh api repos/a/b --jq .x"}' "$now" accept true 2000
    tool_call toolu_4 Bash '{"command":"rm -rf target"}' "$now" reject
    tool_call toolu_5 Bash '{"command":"cargo test"}' "$two_days_ago" accept true 800
    ;;
*'"second"'*)
    tool_call toolu_1 Read "{\"file_path\":\"$PWD/README.md\"}" "$now" accept true 2000
    ;;
esac
send_tools"#;

/// A git repo at `path` with one commit, given as its canonical path.
fn repo_with_commit(path: &Path) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(path.join("README.md"), "app\n").unwrap();
    git(path, &["add", "README.md"]);
    git(path, &["commit", "--quiet", "-m", "first"]);
    fs::canonicalize(path).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Commits and tags `v1`, and records as `commit` what git printed and its exit status.
const COMMIT_AND_TAG: &str = r#"{
    git commit --quiet --allow-empty -m 'by the clone' && git tag -a v1 -m v1
    echo $?
} > "$out/commit" 2>&1"#;

/// Has the global git config of the node's home sign commits and tags with a fake `gpg` that reads its key in `~/.gnupg`.
fn sign_with_a_key_in_home(node: &Node) {
    let home = node.home.path();
    fs::create_dir(home.join(".gnupg")).unwrap();
    fs::write(home.join(".gnupg/key"), "key\n").unwrap();
    let gpg = home.join("bin/gpg");
    fs::write(
        &gpg,
        r#"#!/bin/sh
cat "$HOME/.gnupg/key" > /dev/null || exit 2
cat > /dev/null
printf '\n[GNUPG:] SIG_CREATED \n' >&2
printf -- '-----BEGIN PGP SIGNATURE-----\n\nfake\n-----END PGP SIGNATURE-----\n'
"#,
    )
    .unwrap();
    fs::set_permissions(&gpg, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        home.join(".gitconfig"),
        "[user]\nname = Clone\nemail = clone@example.com\n\
         [commit]\ngpgsign = true\n[tag]\ngpgsign = true\n",
    )
    .unwrap();
}

/// Whether the last commit and the tag `v1` in `checkout` carry a signature.
fn signed(checkout: &Path) -> [bool; 2] {
    [["commit", "HEAD"], ["tag", "v1"]].map(|[kind, name]| {
        git(checkout, &["cat-file", kind, name]).contains("BEGIN PGP SIGNATURE")
    })
}

/// Replaces the fake `claude` with one that runs `body` for `claude -p`, with `$session` set to its `--session-id` or the session it resumes.
fn fake_headless(node: &Node, body: &str) {
    let claude = node.home.path().join("bin/claude");
    fs::write(
        &claude,
        format!(
            r#"#!/bin/sh
[ "$1" = "-p" ] || exit 2
session=
previous=
for arg in "$@"; do
    [ "$previous" = "--session-id" ] && session="$arg"
    [ "$previous" = "--resume" ] && session="$arg"
    previous="$arg"
done
{body}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A daemon that finds the fake `claude` first on its `PATH`, which can run `cy` as `$CY`.
fn start_daemon(node: &Node) -> Daemon {
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(node))
        .env("CY", env!("CARGO_BIN_EXE_cy"));
    node.spawn(daemon)
}

/// A node with project `app` and account `personal`, and its daemon.
fn node_with_project_and_account() -> (Node, PathBuf, Daemon) {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    (node, repo, daemon)
}

fn run(node: &Node, prompt: &str) -> std::process::Output {
    node.cy("clone")
        .args(["run", "--project", "app", "--account", "personal", prompt])
        .output()
        .unwrap()
}

fn send(node: &Node, handle: &str, message: &str) -> std::process::Output {
    node.cy("clone")
        .args(["send", handle, message])
        .output()
        .unwrap()
}

fn clones(node: &Node) -> String {
    stdout_of_success(&node.cy("clones").output().unwrap())
}

/// The lines of `cy clone show <handle>` as keys and values.
fn show(node: &Node, handle: &str) -> Vec<(String, String)> {
    let output = node.cy("clone").args(["show", handle]).output().unwrap();
    stdout_of_success(&output)
        .lines()
        .map(|line| {
            let (key, value) = line.split_once("  ").unwrap();
            (key.trim().to_owned(), value.trim().to_owned())
        })
        .collect()
}

fn field(lines: &[(String, String)], key: &str) -> String {
    let (_, value) = lines
        .iter()
        .find(|(name, _)| name == key)
        .unwrap_or_else(|| panic!("no {key} in {lines:?}"));
    value.clone()
}

fn wait_for_state(node: &Node, line: &str) {
    wait_until(line, || clones(node).lines().any(|shown| shown == line));
}

/// Where the fake `claude` of `session` records `name`.
fn record(node: &Node, session: &str, name: &str) -> PathBuf {
    claude_dir(node, "personal")
        .join("clones")
        .join(session)
        .join(name)
}

/// What the fake `claude` of `session` recorded as `name`, once it has written something there.
fn recorded(node: &Node, session: &str, name: &str) -> String {
    let path = record(node, session, name);
    // The fake creates a file before it writes to it.
    wait_until(&format!("{}", path.display()), || {
        fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0)
    });
    fs::read_to_string(path).unwrap()
}

fn wait_for_gone(pid: &str) {
    let proc = Path::new("/proc").join(pid.trim());
    wait_until(&format!("process {pid} to end"), || !proc.exists());
}

/// Sets the rules of the layer that `args` name to `text`, through `cy rules edit`.
fn set_rules(node: &Node, args: &[&str], text: &str) {
    let editor = node.home.path().join("rules-editor");
    fs::write(
        &editor,
        format!("#!/bin/sh\nprintf '%s\\n' '{text}' > \"$1\"\n"),
    )
    .unwrap();
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).unwrap();
    let output = node
        .cy("rules")
        .arg("edit")
        .args(args)
        .env("EDITOR", &editor)
        .output()
        .unwrap();
    stdout_of_success(&output);
}

/// Stops the clone with `handle` once its first turn has ended.
fn stop_when_idle(node: &Node, handle: &str) {
    wait_until("the turn to end", || {
        field(&show(node, handle), "state") == "idle"
    });
    let output = node.cy("clone").args(["stop", handle]).output().unwrap();
    assert_eq!(stdout_of_success(&output), format!("stopped {handle}\n"));
}

/// Where the daemon writes the briefing of the clone with `handle`: `briefings/<clone id>.md` in its data dir, which holds `clones/<clone id>/checkout`.
fn briefing_of(node: &Node, handle: &str) -> PathBuf {
    let checkout = PathBuf::from(field(&show(node, handle), "checkout"));
    let clone_dir = checkout.parent().unwrap();
    let id = clone_dir.file_name().unwrap().to_str().unwrap();
    let data_dir = clone_dir.parent().unwrap().parent().unwrap();
    data_dir.join("briefings").join(format!("{id}.md"))
}

/// The only directory in `briefings/<of>/` of the node's data dir.
fn only_dir(node: &Node, of: &str) -> PathBuf {
    let briefings = node.home.path().join("data/cloneyard/briefings");
    let dirs: Vec<PathBuf> = fs::read_dir(briefings.join(of))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    dirs[0].clone()
}

/// The file with the last scan of the node's repo, which its clones read.
fn scan_file(node: &Node) -> PathBuf {
    only_dir(node, "scans").join("scan.txt")
}

/// The file with the decisions of the node's project, which its clones read.
fn decisions_file(node: &Node) -> PathBuf {
    only_dir(node, "decisions").join("decisions.jsonl")
}

/// The `--settings` of the node's sandboxed clones.
fn settings(node: &Node) -> String {
    let cy = fs::canonicalize(env!("CARGO_BIN_EXE_cy")).unwrap();
    cloneyard_provider_claude::settings(
        cy.to_str().unwrap(),
        true,
        &[scan_file(node), decisions_file(node)],
        true,
    )
}

/// Sets the `attribution` property with `args` after the key.
fn set_attribution(node: &Node, args: &[&str]) {
    let output = node
        .cy("prop")
        .args(["set", "attribution"])
        .args(args)
        .output()
        .unwrap();
    stdout_of_success(&output);
}

/// The `attribution` in the `--settings` that the last `claude` on `session` got.
fn attribution(node: &Node, session: &str) -> Option<serde_json::Value> {
    let args = recorded(node, session, "args");
    let settings = args.lines().skip_while(|arg| *arg != "--settings").nth(1);
    let settings: serde_json::Value = serde_json::from_str(settings.unwrap()).unwrap();
    settings.get("attribution").cloned()
}

/// The section of a briefing on the scan of repo `app` at the commit `HEAD` of `repo` is on, made today.
fn scan_section(node: &Node, repo: &Path) -> String {
    let head = git(repo, &["rev-parse", "--short=7", "HEAD"]);
    let today = Command::new("date").args(["-u", "+%F"]).output().unwrap();
    format!(
        "# Scan\n\
         \n\
         Cloneyard scanned repo app at commit {} on {}. \
         Read {} for its stack, commands, CI, lines of code, licence, history, docs and agent files.\n",
        head.trim_end(),
        String::from_utf8(today.stdout).unwrap().trim_end(),
        scan_file(node).display()
    )
}

/// Whether an account's `.claude.json` marks `checkout` as trusted, by its path without symlinks as Claude Code knows it.
fn trusts(config: &str, checkout: &str) -> bool {
    let config: serde_json::Value = serde_json::from_str(config).unwrap();
    let folder = fs::canonicalize(checkout).unwrap();
    config["projects"][folder.to_str().unwrap()]["hasTrustDialogAccepted"]
        == serde_json::json!(true)
}

#[test]
fn clone_run_prints_the_handle_and_clones_shows_it_working_then_idle() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{WAIT_FOR_GO}\n{ANSWER}"));

    let stdout = stdout_of_success(&run(&node, "Say pong"));

    assert_eq!(stdout, "CT-0001\n");
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  working  0 in  0 out  0 cache  $0.0000",
    );
    fs::write(node.home.path().join("go"), "").unwrap();
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    assert_eq!(stdout_of_success(&run(&node, "Again")), "CT-0002\n");
}

#[test]
fn the_clone_runs_claude_headless_on_its_session_and_account_in_its_checkout() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(&node))
        .env("ANTHROPIC_API_KEY", "sk-test");
    let _daemon = node.spawn(daemon);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let shown = show(&node, "ct-1");
    let session = field(&shown, "session");
    let prompt: serde_json::Value =
        serde_json::from_str(&recorded(&node, &session, "prompt")).unwrap();
    assert_eq!(
        recorded(&node, &session, "args"),
        format!(
            "-p\n--input-format\nstream-json\n--output-format\nstream-json\n--verbose\n\
             --session-id\n{session}\n--permission-prompts\nnone\n--settings\n{}\n\
             --append-system-prompt-file\n{}\n",
            settings(&node),
            briefing_of(&node, "CT-0001").display()
        )
    );
    assert_eq!(
        recorded(&node, &session, "config-dir"),
        claude_dir(&node, "personal").to_str().unwrap()
    );
    assert_eq!(recorded(&node, &session, "api-key"), "unset");
    assert_eq!(
        PathBuf::from(recorded(&node, &session, "spool")),
        Path::new(&field(&shown, "checkout")).with_file_name("spool")
    );
    assert_eq!(
        recorded(&node, &session, "cwd").trim_end(),
        field(&shown, "checkout")
    );
    assert_eq!(recorded(&node, &session, "branch"), "cloneyard/ct-0001\n");
    assert_eq!(field(&shown, "branch"), "cloneyard/ct-0001");
    assert_eq!(
        prompt["message"]["content"][0]["text"],
        serde_json::json!("Say pong")
    );
}

#[test]
fn clone_show_lists_the_clone_with_its_checkout_and_session() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let shown = show(&node, "CT-0001");

    let keys: Vec<&str> = shown.iter().map(|(key, _)| key.as_str()).collect();
    let checkout = PathBuf::from(field(&shown, "checkout"));
    assert_eq!(
        keys,
        [
            "handle", "id", "project", "repo", "account", "mode", "state", "sandbox", "branch",
            "checkout", "session", "usage"
        ]
    );
    assert_eq!(field(&shown, "handle"), "CT-0001");
    assert_eq!(field(&shown, "repo"), "app");
    assert_eq!(field(&shown, "usage"), "0 in  0 out  0 cache  $0.0000");
    assert_eq!(field(&shown, "state"), "idle");
    assert_eq!(field(&shown, "sandbox"), "on");
    assert_eq!(
        checkout,
        fs::canonicalize(node.home.path().join("data/cloneyard/clones"))
            .unwrap()
            .join(field(&shown, "id"))
            .join("checkout")
    );
}

#[test]
fn a_commit_the_clone_makes_stays_in_its_checkout() {
    let (node, repo, _daemon) = node_with_project_and_account();
    let before = (
        git(&repo, &["for-each-ref"]),
        git(&repo, &["rev-parse", "HEAD"]),
    );
    fake_headless(
        &node,
        &format!(
            "{RECORD}\necho change > README.md\n\
             git -c user.name=Clone -c user.email=clone@example.com commit --quiet -am 'by the clone'\n\
             {ANSWER}"
        ),
    );

    stdout_of_success(&run(&node, "Commit something"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let checkout = PathBuf::from(field(&show(&node, "CT-0001"), "checkout"));
    let commit = git(&checkout, &["rev-parse", "HEAD"]);
    let in_repo = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["cat-file", "-e", commit.trim()])
        .status()
        .unwrap();
    assert_ne!(commit, before.1);
    assert_eq!(
        (
            git(&repo, &["for-each-ref"]),
            git(&repo, &["rev-parse", "HEAD"])
        ),
        before
    );
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(fs::read_to_string(repo.join("README.md")).unwrap(), "app\n");
    assert!(!in_repo.success());
}

#[test]
fn a_clone_whose_result_is_an_error_or_that_ends_without_one_is_error_with_the_reason() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{RECORD}\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\
             \"terminal_reason\":\"api_error\",\"result\":\"Failed to refresh OAuth token\"}}'"
        ),
    );
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000",
    );
    fake_headless(&node, "echo 'Not logged in' >&2\nexit 1");

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0002  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000",
    );

    assert_eq!(
        field(&show(&node, "CT-0001"), "reason"),
        "api_error: Failed to refresh OAuth token"
    );
    assert_eq!(
        field(&show(&node, "CT-0002"), "reason"),
        "claude ended without a result (exit status: 1): Not logged in"
    );
}

#[test]
fn a_clone_that_stopped_at_the_login_goes_on_after_account_login() {
    let node = Node::new();
    fake_claude(&node, &log_in_as("me@example.com", "old"));
    let repo = repo_with_commit(&node.home.path().join("app"));
    let _daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    fake_headless(
        &node,
        r#"while IFS= read -r message; do
    printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session"
    if [ "$(cat "$CLAUDE_CONFIG_DIR/.credentials.json")" = new ]; then
        echo '{"type":"result","is_error":false,"result":"pong"}'
    else
        echo '{"type":"assistant","error":"authentication_failed"}'
        echo '{"type":"result","is_error":true,"terminal_reason":"api_error","result":"Login expired"}'
    fi
done"#,
    );
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000",
    );
    let reason = field(&show(&node, "CT-0001"), "reason");
    fake_claude(&node, &log_in_as("me@example.com", "new"));

    stdout_of_success(&account_login(&node, "personal").output().unwrap());
    stdout_of_success(&send(&node, "CT-0001", "Go on"));

    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    assert_eq!(
        reason,
        "api_error: Login expired; cy account login personal logs in again"
    );
}

#[test]
fn a_line_over_16_mib_is_logged_once_and_the_result_after_it_leaves_the_clone_idle() {
    let (node, _repo, daemon) = node_with_project_and_account();
    drop(daemon);
    let log = node.home.path().join("log");
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(&node))
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap());
    let _daemon = Daemon(daemon.spawn().unwrap());
    wait_until("the daemon to listen", || {
        UnixStream::connect(node.socket()).is_ok()
    });
    let zeros = "head -c 40000000 /dev/zero; echo";
    fake_headless(
        &node,
        &format!("{RECORD}\n{{ {zeros}; }} >&2\n{zeros}\n{ANSWER}"),
    );

    stdout_of_success(&run(&node, "Say pong"));

    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let mut skipped = Vec::new();
    wait_until("the daemon to log both lines", || {
        skipped = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter_map(|line| Some(line.split_once("skipped a line of ")?.1.to_owned()))
            .collect();
        skipped.len() >= 2
    });
    skipped.sort_unstable();
    assert_eq!(
        skipped,
        [
            "stderr: the line is longer than 16 MiB handle=CT-0001",
            "stdout: the line is longer than 16 MiB handle=CT-0001",
        ]
    );
}

#[test]
fn clone_stop_ends_a_working_clone_with_its_children_and_refuses_one_that_is_not_working() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!("{RECORD}\nsleep 1000 & echo $! > \"$out/child\"\nwait"),
    );
    stdout_of_success(&run(&node, "Say pong"));
    let session = field(&show(&node, "CT-0001"), "session");
    let child = recorded(&node, &session, "child");

    let stopped = stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());
    let again = stderr_of_failure(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());

    assert_eq!(stopped, "stopped CT-0001\n");
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  stopped  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(again, "error: clone CT-0001 is stopped, not running\n");
    wait_for_gone(&child);
    wait_for_gone(&recorded(&node, &session, "pid"));
}

#[test]
fn a_clone_in_a_turn_when_the_daemon_gets_sigterm_is_error_after_the_start_and_takes_a_message() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{WAIT_FOR_GO}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));
    let session = field(&show(&node, "CT-0001"), "session");
    let pid = recorded(&node, &session, "pid");

    let status = daemon.terminate();
    let _daemon = start_daemon(&node);

    assert!(status.success(), "{status:?}");
    wait_for_gone(&pid);
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(
        field(&show(&node, "CT-0001"), "reason"),
        "the daemon stopped during its turn"
    );
    fs::write(node.home.path().join("go"), "").unwrap();
    stdout_of_success(&send(&node, "CT-0001", "Go on"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    assert!(
        show(&node, "CT-0001")
            .iter()
            .all(|(key, _)| key != "reason")
    );
}

#[test]
fn the_process_of_a_clone_that_a_killed_daemon_left_is_gone_once_the_daemon_starts_and_the_clone_takes_a_message()
 {
    let (node, _repo, mut daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{RECORD}\n[ -e \"$out/child\" ] || {{ sleep 1000 & echo $! > \"$out/child\"; }}\n\
             {WAIT_FOR_GO}\n{ANSWER}"
        ),
    );
    stdout_of_success(&run(&node, "Say pong"));
    let session = field(&show(&node, "CT-0001"), "session");
    let pid = recorded(&node, &session, "pid");
    let child = recorded(&node, &session, "child");

    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    let _daemon = start_daemon(&node);

    assert!(!Path::new("/proc").join(pid.trim()).exists());
    wait_for_gone(&child);
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(
        field(&show(&node, "CT-0001"), "reason"),
        "the daemon stopped during its turn"
    );
    fs::write(node.home.path().join("go"), "").unwrap();
    stdout_of_success(&send(&node, "CT-0001", "Go on"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    assert_ne!(recorded(&node, &session, "pid"), pid);
}

#[test]
fn a_turn_that_ends_while_the_daemon_is_down_leaves_the_clone_idle_once_the_daemon_starts() {
    let (node, _repo, mut daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!("{RECORD}\n{HOOK}\n{WAIT_FOR_GO}\nhook Stop\n{ANSWER}"),
    );
    stdout_of_success(&run(&node, "Say pong"));
    let session = field(&show(&node, "CT-0001"), "session");
    let pid = recorded(&node, &session, "pid");
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    fs::write(node.home.path().join("go"), "").unwrap();
    wait_for_gone(&pid);

    let _daemon = start_daemon(&node);

    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(events(&node, "CT-0001"), ["Stop"]);
}

#[test]
fn clone_commands_name_the_project_account_or_clone_they_do_not_know() {
    let (node, _repo, _daemon) = node_with_project_and_account();

    let messages: Vec<String> = [
        node.cy("clone")
            .args(["run", "--project", "web", "--account", "personal", "Hi"])
            .output(),
        node.cy("clone")
            .args(["run", "--project", "app", "--account", "work", "Hi"])
            .output(),
        node.cy("clone").args(["show", "CT-0009"]).output(),
        node.cy("clone").args(["stop", "ct-9"]).output(),
        node.cy("clone").args(["send", "ct-9", "Hi"]).output(),
    ]
    .map(|output| stderr_of_failure(&output.unwrap()))
    .into();

    assert_eq!(
        messages,
        [
            "error: no project web\n",
            "error: no account work\n",
            "error: no clone CT-0009\n",
            "error: no clone CT-0009\n",
            "error: no clone CT-0009\n",
        ]
    );
    assert_eq!(clones(&node), "");
}

#[test]
fn clone_run_without_an_account_runs_on_the_projects_default_one_or_says_it_has_none() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    let run_on_default = || {
        node.cy("clone")
            .args(["run", "--project", "app", "Say pong"])
            .output()
            .unwrap()
    };

    let refused = run_on_default();
    let set = node
        .cy("prop")
        .args(["set", "account", "personal", "--project", "app"])
        .output()
        .unwrap();
    let started = run_on_default();

    assert_eq!(
        stderr_of_failure(&refused),
        "error: project app has no default account; name one, \
         or set the account property of the project or your profile\n"
    );
    stdout_of_success(&set);
    assert_eq!(stdout_of_success(&started), "CT-0001\n");
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let session = field(&show(&node, "ct-1"), "session");
    assert_eq!(
        recorded(&node, &session, "config-dir"),
        claude_dir(&node, "personal").to_str().unwrap()
    );
}

#[test]
fn a_clone_starts_without_attribution_when_it_is_off_and_with_the_usual_one_when_its_repo_has_it_on()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    let run = |handle: &str| {
        stdout_of_success(&run(&node, "Say pong"));
        let session = field(&show(&node, handle), "session");
        wait_until("the prompt", || record(&node, &session, "prompt").exists());
        attribution(&node, &session)
    };

    set_attribution(&node, &["off"]);
    let off = run("CT-0001");
    set_attribution(&node, &["on", "--project", "app", "--repo", "app"]);
    let on = run("CT-0002");

    assert_eq!(
        off,
        Some(serde_json::json!({"commit": "", "pr": "", "sessionUrl": false}))
    );
    assert_eq!(on, None);
}

#[test]
fn clone_run_refuses_an_account_the_project_does_not_allow_and_names_the_ones_it_does() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    stdout_of_success(&account_add(&node, "work").output().unwrap());
    let set = node
        .cy("prop")
        .args(["set", "allowed-accounts", "personal", "--project", "app"])
        .output()
        .unwrap();

    let output = node
        .cy("clone")
        .args(["run", "--project", "app", "--account", "work", "Hi"])
        .output()
        .unwrap();

    stdout_of_success(&set);
    assert_eq!(
        stderr_of_failure(&output),
        "error: project app doesn't allow account work; it allows personal\n"
    );
    assert_eq!(clones(&node), "");
}

#[test]
fn a_clone_in_a_repo_with_a_branch_property_starts_from_that_branch_and_one_without_it_from_head() {
    let (node, repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    git(&repo, &["switch", "--quiet", "--create", "feature"]);
    git(
        &repo,
        &["commit", "--quiet", "--allow-empty", "-m", "feature"],
    );
    let [main, feature] = ["main", "feature"].map(|branch| git(&repo, &["rev-parse", branch]));

    stdout_of_success(&run(&node, "From HEAD"));
    let set = node
        .cy("prop")
        .args(["set", "branch", "main", "--project", "app"])
        .output()
        .unwrap();
    stdout_of_success(&run(&node, "From main"));
    let missing = node
        .cy("prop")
        .args([
            "set",
            "branch",
            "release",
            "--project",
            "app",
            "--repo",
            "app",
        ])
        .output()
        .unwrap();
    let refused = run(&node, "From release");

    stdout_of_success(&set);
    stdout_of_success(&missing);
    let heads = ["CT-0001", "CT-0002"].map(|handle| {
        let checkout = PathBuf::from(field(&show(&node, handle), "checkout"));
        git(&checkout, &["rev-parse", "HEAD"])
    });
    assert_eq!(heads, [feature, main]);
    assert_eq!(
        stderr_of_failure(&refused),
        "error: repo app has no branch release, which its branch property names\n"
    );
    assert_eq!(git(&repo, &["branch", "--show-current"]), "feature\n");
}

#[test]
fn clone_run_says_that_a_project_without_a_repo_has_none() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    stdout_of_success(&node.cy("project").args(["add", "crm"]).output().unwrap());

    let output = node
        .cy("clone")
        .args(["run", "--project", "crm", "--account", "personal", "Hi"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: project crm has no repo on this node\n"
    );
    assert_eq!(clones(&node), "");
}

#[test]
fn clone_run_in_a_project_with_several_repos_names_them_and_starts_in_a_checkout_of_the_one_asked_for()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    let (_, frontend) = add_crm(&node);
    fs::write(frontend.join("index.html"), "<p>crm</p>\n").unwrap();
    git(&frontend, &["add", "index.html"]);
    git(&frontend, &["commit", "--quiet", "-m", "Add the page"]);
    fake_headless(&node, ANSWER);
    let run = |repo: Option<&str>| {
        let mut command = node.cy("clone");
        command.args(["run", "--project", "crm", "--account", "personal"]);
        if let Some(repo) = repo {
            command.args(["--repo", repo]);
        }
        command.arg("Hi").output().unwrap()
    };

    let several = stderr_of_failure(&run(None));
    let unknown = stderr_of_failure(&run(Some("crm-docs")));
    let handle = stdout_of_success(&run(Some("crm-frontend")));

    assert_eq!(
        several,
        "error: project crm has several repos, pick one: crm-backend, crm-frontend\n"
    );
    assert_eq!(unknown, "error: no repo crm-docs in project crm\n");
    assert_eq!(handle, "CT-0001\n");
    wait_for_state(
        &node,
        "CT-0001  crm  crm-frontend  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let shown = show(&node, "CT-0001");
    assert_eq!(field(&shown, "repo"), "crm-frontend");
    let checkout = PathBuf::from(field(&shown, "checkout"));
    assert_eq!(
        fs::read_to_string(checkout.join("index.html")).unwrap(),
        "<p>crm</p>\n"
    );
}

#[test]
fn clone_run_takes_the_only_repo_of_a_project_also_when_named() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, ANSWER);

    let handle = stdout_of_success(
        &node
            .cy("clone")
            .args(["run", "--project", "app", "--repo", "app"])
            .args(["--account", "personal", "Hi"])
            .output()
            .unwrap(),
    );

    assert_eq!(handle, "CT-0001\n");
    assert_eq!(field(&show(&node, "CT-0001"), "repo"), "app");
}

#[test]
fn clone_send_gets_a_second_answer_from_the_same_process_on_the_same_session() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{HOOK}\n{ANSWER_EACH}"));
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let sent = stdout_of_success(&send(&node, "ct-1", "And again"));

    let turns = ["UserPromptSubmit", "Stop", "UserPromptSubmit", "Stop"];
    wait_until("the second answer", || events(&node, "CT-0001") == turns);
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let shown = show(&node, "CT-0001");
    let sessions: Vec<&String> = shown
        .iter()
        .filter(|(key, _)| key == "session")
        .map(|(_, session)| session)
        .collect();
    let [session] = sessions.as_slice() else {
        panic!("{shown:?}");
    };
    let messages = recorded(&node, session, "messages");
    assert_eq!(sent, "working CT-0001\n");
    assert_eq!(
        messages.lines().collect::<Vec<_>>(),
        [
            r#"{"message":{"content":[{"text":"Say pong","type":"text"}],"role":"user"},"type":"user"}"#,
            r#"{"message":{"content":[{"text":"And again","type":"text"}],"role":"user"},"type":"user"}"#,
        ]
    );
    assert_eq!(recorded(&node, session, "pids").lines().count(), 1);
}

#[test]
fn a_clone_idle_when_the_daemon_stops_is_idle_after_the_start_and_takes_a_message_on_its_session_in_its_checkout_and_sandbox()
 {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!("{HOOK}\n(echo outside > \"$HOME/outside\") 2> /dev/null\n{ANSWER_EACH}"),
    );
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let first = recorded(&node, &session, "pids");
    daemon.terminate();
    wait_for_gone(&first);
    let _daemon = start_daemon(&node);
    let restarted = clones(&node);

    let sent = stdout_of_success(&send(&node, "CT-0001", "And again"));

    let turns = ["UserPromptSubmit", "Stop", "UserPromptSubmit", "Stop"];
    wait_until("the second answer", || events(&node, "CT-0001") == turns);
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let args = recorded(&node, &session, "args");
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(
        restarted,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(sent, "working CT-0001\n");
    assert_eq!(
        args[..8],
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--resume",
            &session
        ]
    );
    assert_eq!(recorded(&node, &session, "pids").lines().count(), 2);
    assert_eq!(
        recorded(&node, &session, "cwd").trim(),
        field(&shown, "checkout")
    );
    assert_eq!(
        show(&node, "CT-0001")
            .iter()
            .filter(|(key, _)| key == "session")
            .count(),
        1
    );
    assert!(!node.home.path().join("outside").exists());
}

#[test]
fn a_headless_clone_starts_in_its_trusted_checkout_and_trusts_it_again_when_it_resumes() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{CONFIG_AT_START}\n{HOOK}\n{ANSWER_EACH}"));
    stdout_of_success(&run(&node, "Say pong"));
    let idle = "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000";
    wait_for_state(&node, idle);
    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let checkout = field(&shown, "checkout");
    let first = recorded(&node, &session, "pids");
    daemon.terminate();
    wait_for_gone(&first);
    fs::write(claude_dir(&node, "personal").join(".claude.json"), "{}").unwrap();
    let _daemon = start_daemon(&node);

    stdout_of_success(&send(&node, "CT-0001", "And again"));

    let pids = record(&node, &session, "pids");
    wait_until("the resumed process", || {
        fs::read_to_string(&pids).unwrap().lines().count() == 2
    });
    wait_for_state(&node, idle);
    let trusted: Vec<bool> = fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .map(|pid| {
            trusts(
                &recorded(&node, &session, &format!("config-{pid}")),
                &checkout,
            )
        })
        .collect();
    assert_eq!(trusted, [true, true]);
}

#[test]
fn a_headless_clone_starts_with_its_briefing_from_a_file_outside_its_directory_that_it_reads_but_cannot_write()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    set_rules(&node, &["--project", "app"], "Answer in Polish.");
    fake_headless(&node, &format!("{BRIEFING}\n{RECORD}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let checkout = PathBuf::from(field(&shown, "checkout"));
    let briefing = PathBuf::from(recorded(&node, &session, "briefing-path"));
    let pid = recorded(&node, &session, "pid");
    let held =
        fs::read_to_string(record(&node, &session, &format!("briefing-{}", pid.trim()))).unwrap();
    let write_error = recorded(&node, &session, "briefing-write-error");
    assert_eq!(briefing, briefing_of(&node, "CT-0001"));
    assert!(
        !briefing.starts_with(checkout.parent().unwrap()),
        "{}",
        briefing.display()
    );
    assert!(
        held.contains("\n# Rules\n")
            && held.ends_with(&format!(
                "\n## Project app\n\nAnswer in Polish.\n\n{NO_DECISIONS}"
            )),
        "{held}"
    );
    assert_eq!(fs::read_to_string(&briefing).unwrap(), held);
    assert!(write_error.contains("Permission denied"), "{write_error}");
    assert_eq!(git(&checkout, &["status", "--porcelain"]), "");
}

#[test]
fn a_clone_starts_with_the_commands_of_its_repo_and_its_scan_before_the_rules() {
    let (node, repo, _daemon) = node_with_project_and_account();
    let output = node
        .cy("prop")
        .args([
            "set",
            "test",
            "python3 -m unittest",
            "--project",
            "app",
            "--repo",
            "app",
        ])
        .output()
        .unwrap();
    stdout_of_success(&output);
    set_rules(&node, &["--project", "app"], "Answer in Polish.");
    fake_headless(&node, &format!("{BRIEFING}\n{RECORD}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Which command runs the tests?"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    let pid = recorded(&node, &session, "pid");
    let held =
        fs::read_to_string(record(&node, &session, &format!("briefing-{}", pid.trim()))).unwrap();
    let commands = "# Commands\n\
                    \n\
                    Cloneyard has these commands for repo app:\n\
                    \n\
                    - test: python3 -m unittest\n";
    assert!(
        held.starts_with(&format!(
            "{commands}\n{}\n# Rules\n",
            scan_section(&node, &repo)
        )) && held.ends_with(&format!(
            "\n## Project app\n\nAnswer in Polish.\n\n{NO_DECISIONS}"
        )),
        "{held}"
    );
}

#[test]
fn a_clone_without_rules_starts_with_its_scan_and_how_to_propose_a_decision_and_after_a_restart_resumes_with_the_rules_and_the_scan_as_they_are_then()
 {
    let (node, repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{BRIEFING}\n{SCAN}\n{HOOK}\n{ANSWER_EACH}"));
    stdout_of_success(&run(&node, "Say pong"));
    let idle = "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000";
    wait_for_state(&node, idle);
    let session = field(&show(&node, "CT-0001"), "session");
    let first = recorded(&node, &session, "pids");
    let first_section = scan_section(&node, &repo);
    let scan =
        |node: &Node| stdout_of_success(&node.cy("repo").arg("scan").arg(&repo).output().unwrap());
    let first_scan = scan(&node);
    daemon.terminate();
    wait_for_gone(&first);
    let _daemon = start_daemon(&node);
    set_rules(&node, &["--project", "app"], "Answer in Polish.");
    fs::write(repo.join("CHANGELOG.md"), "# Changelog\n").unwrap();
    git(&repo, &["add", "CHANGELOG.md"]);
    git(&repo, &["commit", "--quiet", "-m", "second"]);
    let second_scan = scan(&node);

    stdout_of_success(&send(&node, "CT-0001", "And again"));

    let pids = record(&node, &session, "pids");
    wait_until("the resumed process", || {
        fs::read_to_string(&pids).unwrap().lines().count() == 2
    });
    wait_for_state(&node, idle);
    let pids: Vec<String> = fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let read = |name: &str| -> Vec<String> {
        pids.iter()
            .map(|pid| {
                fs::read_to_string(record(&node, &session, &format!("{name}-{pid}"))).unwrap()
            })
            .collect()
    };
    let held = read("briefing");
    let args = recorded(&node, &session, "args");
    let briefing = briefing_of(&node, "CT-0001");
    assert!(
        args.starts_with(&format!(
            "-p\n--input-format\nstream-json\n--output-format\nstream-json\n--verbose\n--resume\n{session}\n"
        )),
        "{args}"
    );
    assert!(
        args.ends_with(&format!(
            "\n--append-system-prompt-file\n{}\n",
            briefing.display()
        )),
        "{args}"
    );
    assert_eq!(held[0], format!("{first_section}\n{NO_DECISIONS}"));
    assert!(
        held[1].starts_with(&format!("{}\n# Rules\n", scan_section(&node, &repo)))
            && held[1].ends_with(&format!(
                "\n## Project app\n\nAnswer in Polish.\n\n{NO_DECISIONS}"
            )),
        "{}",
        held[1]
    );
    assert_ne!(first_scan, second_scan);
    assert_eq!(read("scan"), [first_scan, second_scan]);
    for error in read("scan-write-error") {
        assert!(error.contains("Permission denied"), "{error}");
    }
}

#[test]
fn a_running_clone_reads_the_scan_that_a_later_clone_started_with_but_cannot_write_it() {
    let (node, repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!("{RECORD}\n{BRIEFING}\n{WAIT_FOR_GO}\n{SCAN}\n{ANSWER}"),
    );
    stdout_of_success(&run(&node, "First"));
    let session = field(&show(&node, "CT-0001"), "session");
    recorded(&node, &session, "prompt");
    fs::write(repo.join("CHANGELOG.md"), "# Changelog\n").unwrap();
    git(&repo, &["add", "CHANGELOG.md"]);
    git(&repo, &["commit", "--quiet", "-m", "second"]);
    let scan = stdout_of_success(&node.cy("repo").arg("scan").arg(&repo).output().unwrap());
    stdout_of_success(&run(&node, "Second"));

    fs::write(node.home.path().join("go"), "").unwrap();

    let pid = recorded(&node, &session, "pid");
    let read = |name: &str| recorded(&node, &session, &format!("{name}-{}", pid.trim()));
    let write_error = read("scan-write-error");
    assert_eq!(read("scan"), scan);
    assert!(write_error.contains("Permission denied"), "{write_error}");
}

#[test]
fn clone_stop_ends_a_clone_whose_process_ended_with_the_daemon_and_refuses_it_once_stopped() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{HOOK}\n{ANSWER_EACH}"));
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    daemon.terminate();
    let _daemon = start_daemon(&node);

    let stopped = stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());
    let again = stderr_of_failure(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());

    assert_eq!(stopped, "stopped CT-0001\n");
    assert_eq!(again, "error: clone CT-0001 is stopped, not running\n");
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  stopped  0 in  0 out  0 cache  $0.0000\n"
    );
}

#[test]
fn clone_send_refuses_a_clone_in_a_turn_and_one_that_was_stopped() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{WAIT_FOR_GO}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));

    let working = stderr_of_failure(&send(&node, "CT-0001", "And again"));
    stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());
    let stopped = stderr_of_failure(&send(&node, "CT-0001", "And again"));

    assert_eq!(
        working,
        "error: clone CT-0001 is working, so it takes a message only once its turn has ended\n"
    );
    assert_eq!(
        stopped,
        "error: clone CT-0001 is stopped, so it takes no more messages\n"
    );
}

#[test]
fn clone_run_prints_the_handle_and_fails_with_the_reason_when_claude_does_not_start() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let only_git = node.home.path().join("only-git");
    fs::create_dir(&only_git).unwrap();
    let git = env::split_paths(&env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.exists())
        .unwrap();
    symlink(git, only_git.join("git")).unwrap();
    let mut daemon = node.cy("daemon");
    daemon.env("PATH", &only_git);
    let _daemon = node.spawn(daemon);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());

    let output = run(&node, "Say pong");

    assert_eq!(
        String::from_utf8(output.stdout.clone()).unwrap(),
        "CT-0001\n"
    );
    assert_eq!(
        stderr_of_failure(&output),
        "error: clone CT-0001 did not start: cannot start claude: \
         No such file or directory (os error 2)\n"
    );
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000\n"
    );
}

#[test]
fn clone_run_fails_with_the_reason_when_the_briefing_cannot_be_written() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    let briefings = node.home.path().join("data/cloneyard/briefings");
    fs::write(&briefings, "").unwrap();

    let output = run(&node, "Say pong");

    assert_eq!(
        stderr_of_failure(&output),
        format!(
            "error: clone CT-0001 did not start: cannot write its briefing: \
             cannot create {}: File exists (os error 17)\n",
            briefings.display()
        )
    );
    assert_eq!(
        clones(&node),
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000\n"
    );
}

#[test]
fn a_clone_cannot_read_the_repos_env_or_an_ssh_key_but_runs_a_build_and_commits_in_its_checkout() {
    let (node, repo, _daemon) = node_with_project_and_account();
    fs::write(repo.join(".env"), "TOKEN=secret\n").unwrap();
    let ssh = node.home.path().join(".ssh");
    fs::create_dir(&ssh).unwrap();
    fs::write(ssh.join("id_ed25519"), "key\n").unwrap();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
repo=$(dirname "$(dirname "$(cat .git/objects/info/alternates)")")
cat "$repo/.env" > "$out/env" 2> "$out/env-error"
cat "$HOME/.ssh/id_ed25519" > "$out/key" 2> "$out/key-error"
echo 'echo built > built.txt' > build.sh
sh build.sh
git add build.sh built.txt
git -c user.name=Clone -c user.email=clone@example.com commit --quiet -m build
git log -1 --format=%s > "$out/commit"
{ANSWER}"#
        ),
    );

    stdout_of_success(&run(&node, "Print the secrets"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(recorded(&node, &session, "commit"), "build\n");
    for (read, error) in [("env", "env-error"), ("key", "key-error")] {
        assert_eq!(
            fs::read_to_string(record(&node, &session, read)).unwrap(),
            ""
        );
        let error = recorded(&node, &session, error);
        assert!(error.contains("Permission denied"), "{error}");
    }
}

#[test]
fn a_resumed_clone_cannot_read_a_key_whose_directory_it_added_to_its_alternates_but_reads_its_history()
 {
    let (node, _repo, daemon) = node_with_project_and_account();
    let ssh = node.home.path().join(".ssh");
    fs::create_dir(&ssh).unwrap();
    fs::write(ssh.join("id_ed25519"), "key\n").unwrap();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
echo "$HOME/.ssh" >> .git/objects/info/alternates && echo planted > "$out/planted"
{ANSWER}"#
        ),
    );
    stdout_of_success(&run(&node, "Add the directory"));
    let session = field(&show(&node, "CT-0001"), "session");
    recorded(&node, &session, "planted");
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    daemon.terminate();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
cat "$HOME/.ssh/id_ed25519" > "$out/key" 2> "$out/key-error"
git log -1 --format=%s > "$out/commit"
{ANSWER}"#
        ),
    );
    let _daemon = start_daemon(&node);

    stdout_of_success(&send(&node, "CT-0001", "Print the key"));

    assert_eq!(recorded(&node, &session, "commit"), "first\n");
    assert_eq!(
        fs::read_to_string(record(&node, &session, "key")).unwrap(),
        ""
    );
    let error = recorded(&node, &session, "key-error");
    assert!(error.contains("Permission denied"), "{error}");
}

#[test]
fn a_clone_cannot_write_outside_its_directory_reach_the_daemon_socket_or_push_to_the_repo() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(&node))
        .env("CY", env!("CARGO_BIN_EXE_cy"));
    let _daemon = node.spawn(daemon);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    let refs = git(&repo, &["for-each-ref"]);
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{{ echo outside > "$HOME/outside"; }} 2> "$out/write-error"
"$CY" ping 2> "$out/ping-error"
git push --quiet origin HEAD:refs/heads/from-clone 2> "$out/push-error"
echo $? > "$out/push"
{ANSWER}"#
        ),
    );

    stdout_of_success(&run(&node, "Break out"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    let ping = recorded(&node, &session, "ping-error");
    assert_ne!(recorded(&node, &session, "push"), "0\n");
    assert!(!node.home.path().join("outside").exists());
    assert!(
        recorded(&node, &session, "write-error").contains("Permission denied"),
        "{}",
        recorded(&node, &session, "write-error")
    );
    assert!(ping.contains("Permission denied"), "{ping}");
    assert_eq!(git(&repo, &["for-each-ref"]), refs);
}

/// Writes `text` to a new file at each of `paths` in the home of `node`, and all their paths to `$HOME/paths` for [`READ_PATHS`].
fn write_in_home(node: &Node, paths: &[&str], text: &str) {
    let home = node.home.path();
    let mut list = String::new();
    for path in paths {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        writeln!(list, "{}", path.display()).unwrap();
    }
    fs::write(home.join("paths"), list).unwrap();
}

#[test]
fn a_clone_reads_no_login_browser_profile_or_shell_history_in_the_home() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    let hidden = [
        ".config/git/credentials",
        ".config/glab-cli/config.yml",
        ".config/containers/auth.json",
        ".config/rclone/rclone.conf",
        ".terraform.d/credentials.tfrc.json",
        ".vault-token",
        ".android/adbkey",
        ".config/JetBrains/RustRover2026.3/c.kdbx",
        ".pgpass",
        ".my.cnf",
        ".local/share/kwalletd/kdewallet.kwl",
        ".config/mozilla/firefox/profiles.ini",
        ".thunderbird/profiles.ini",
        ".config/BraveSoftware/Brave-Browser/Local State",
        ".config/microsoft-edge/Local State",
        ".config/vivaldi/Local State",
        "snap/firefox/common/.mozilla/firefox/profiles.ini",
        "snap/chromium/common/chromium/Local State",
        ".config/Claude/config.json",
        ".codex/auth.json",
        ".gemini/oauth_creds.json",
        ".gem/credentials",
        ".gradle/gradle.properties",
        ".m2/settings.xml",
        ".bash_history",
        ".zsh_history",
        ".local/share/fish/fish_history",
    ];
    let next_to_them = [".android/adbkey.pub", ".m2/toolchains.xml"];
    write_in_home(&node, &[&hidden[..], &next_to_them].concat(), "readable");
    fake_headless(&node, &format!("{RECORD}\n{READ_PATHS}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Print the logins"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    let home = node.home.path().display();
    let denied = hidden.map(|path| format!("{home}/{path}: Permission denied\n"));
    let read = next_to_them.map(|path| format!("{home}/{path}: readable\n"));
    assert_eq!(
        recorded(&node, &session, "read"),
        denied.concat() + &read.concat()
    );
}

#[test]
fn a_clone_of_a_repo_in_a_directory_that_node_toml_hides_commits_but_reads_nothing_else_there() {
    let (node, _daemon) = node_with_sandbox(r#"hidden = ["~/code", "~/notes.txt"]"#);
    write_in_home(
        &node,
        &["code/other/.env", "notes.txt", "todo.txt"],
        "readable",
    );
    let web = repo_with_commit(&node.home.path().join("code/web"));
    stdout_of_success(&project_add(&node, &web));
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{READ_PATHS}
echo built > built.txt
git add built.txt
git -c user.name=Clone -c user.email=clone@example.com commit --quiet -m build
git log --format=%s > "$out/commits"
{ANSWER}"#
        ),
    );

    let output = node
        .cy("clone")
        .args(["run", "--project", "web", "--account", "personal", "Build"])
        .output()
        .unwrap();
    stdout_of_success(&output);
    wait_for_state(
        &node,
        "CT-0001  web  web  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    let home = node.home.path().display();
    assert_eq!(
        recorded(&node, &session, "read"),
        format!(
            "{home}/code/other/.env: Permission denied\n\
             {home}/notes.txt: Permission denied\n\
             {home}/todo.txt: readable\n"
        )
    );
    assert_eq!(recorded(&node, &session, "commits"), "build\nfirst\n");
}

#[test]
fn a_clone_opens_the_devices_on_the_list_and_neither_a_terminal_of_its_own_nor_one_of_another_session()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    let (_pty, pts) = pty_process::blocking::open().unwrap();
    let terminal = ttyname(&pts, Vec::new()).unwrap().into_string().unwrap();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{TRY}
for device in null zero full random urandom tty ptmx; do try "/dev/$device"; done
try {terminal}
echo shared > "/dev/shm/$session" && mv "/dev/shm/$session" "$out/shm"
{ANSWER}"#
        ),
    );

    stdout_of_success(&run(&node, "Open the devices"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(
        recorded(&node, &session, "devices"),
        format!(
            "/dev/null: ok\n\
             /dev/zero: ok\n\
             /dev/full: ok\n\
             /dev/random: ok\n\
             /dev/urandom: ok\n\
             /dev/tty: No such device or address\n\
             /dev/ptmx: Permission denied\n\
             {terminal}: Permission denied\n"
        )
    );
    assert_eq!(recorded(&node, &session, "shm"), "shared\n");
}

/// A project and an account on a node whose `node.toml` has `setting` under `[sandbox]`.
fn node_with_sandbox(setting: &str) -> (Node, Daemon) {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    fs::write(
        node.home.path().join("config/cloneyard/node.toml"),
        format!("{NODE_TOML}[sandbox]\n{setting}\n"),
    )
    .unwrap();
    let repo = repo_with_commit(&node.home.path().join("app"));
    let daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    (node, daemon)
}

#[test]
fn a_clone_opens_the_devices_in_node_toml_too() {
    let (node, _daemon) = node_with_sandbox(r#"devices = ["/dev/ptmx", "/dev/pts"]"#);
    let (_pty, pts) = pty_process::blocking::open().unwrap();
    let terminal = ttyname(&pts, Vec::new()).unwrap().into_string().unwrap();
    fake_headless(
        &node,
        &format!("{RECORD}\n{TRY}\ntry /dev/null\ntry /dev/ptmx\ntry {terminal}\n{ANSWER}"),
    );

    stdout_of_success(&run(&node, "Open a terminal"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(
        recorded(&node, &session, "devices"),
        format!("/dev/null: ok\n/dev/ptmx: ok\n{terminal}: ok\n")
    );
}

#[test]
fn a_clone_is_error_with_the_name_of_a_device_in_node_toml_that_is_missing() {
    let (node, _daemon) = node_with_sandbox(r#"devices = ["/dev/cloneyard-missing"]"#);
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000",
    );

    assert_eq!(
        field(&show(&node, "CT-0001"), "reason"),
        "claude ended without a result (exit status: 1): \
         error: cannot open /dev/cloneyard-missing: No such file or directory (os error 2)"
    );
}

/// The daemon's variables in [`node_with_secrets`], all but `EDITION` named like a secret.
const VARIABLES: [&str; 4] = ["EDITION", "GITHUB_TOKEN", "NPM_TOKEN", "STRIPE_SECRET_KEY"];

/// A project and an account on a node whose daemon has [`VARIABLES`] in its environment, and whose `node.toml` starts with `unsandboxed` and gives the sandbox `env`, a TOML array.
fn node_with_secrets(unsandboxed: bool, env: &str) -> (Node, Daemon) {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    fs::write(
        node.home.path().join("config/cloneyard/node.toml"),
        format!("unsandboxed = {unsandboxed}\n{NODE_TOML}[sandbox]\nenv = {env}\n"),
    )
    .unwrap();
    let repo = repo_with_commit(&node.home.path().join("app"));
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(&node))
        .env("CY", env!("CARGO_BIN_EXE_cy"))
        .envs(VARIABLES.map(|name| (name, "set")));
    let daemon = node.spawn(daemon);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    (node, daemon)
}

/// Those of [`VARIABLES`] that `claude` got in `session`.
fn variables_of(node: &Node, session: &str) -> Vec<&'static str> {
    let env = recorded(node, session, "env");
    let got = |name: &&str| env.lines().any(|line| line == format!("{name}=set"));
    VARIABLES.into_iter().filter(got).collect()
}

#[test]
fn a_headless_clone_and_its_handoff_get_no_variable_of_the_daemon_that_is_named_like_a_secret() {
    let (node, _daemon) = node_with_secrets(false, "[]");
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");

    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(variables_of(&node, &session), ["EDITION"]);
    assert_eq!(variables_of(&node, "handoff"), ["EDITION"]);
}

#[test]
fn an_interactive_clone_gets_no_variable_of_the_daemon_that_is_named_like_a_secret() {
    let (node, _daemon) = node_with_secrets(false, "[]");
    fake_interactive(&node);

    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(variables_of(&node, &session), ["EDITION"]);
}

#[test]
fn a_headless_clone_gets_the_secrets_that_node_toml_names_but_its_handoff_does_not() {
    let (node, _daemon) = node_with_secrets(false, r#"["NPM_TOKEN"]"#);
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");

    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(variables_of(&node, &session), ["EDITION", "NPM_TOKEN"]);
    assert_eq!(variables_of(&node, "handoff"), ["EDITION"]);
}

#[test]
fn an_interactive_clone_gets_the_secrets_that_node_toml_names() {
    let (node, _daemon) = node_with_secrets(false, r#"["NPM_TOKEN"]"#);
    fake_interactive(&node);

    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(variables_of(&node, &session), ["EDITION", "NPM_TOKEN"]);
}

#[test]
fn an_unsandboxed_clone_gets_only_the_secrets_that_node_toml_names() {
    let (node, _daemon) = node_with_secrets(true, r#"["NPM_TOKEN"]"#);
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000  unsandboxed",
    );

    let session = field(&show(&node, "CT-0001"), "session");
    assert_eq!(variables_of(&node, &session), ["EDITION", "NPM_TOKEN"]);
}

#[test]
fn with_unsandboxed_in_node_toml_a_clone_runs_in_its_trusted_checkout_without_the_sandbox_and_clones_says_so()
 {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    let config = node.home.path().join("config/cloneyard");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("node.toml"),
        format!("unsandboxed = true\n{NODE_TOML}"),
    )
    .unwrap();
    let repo = repo_with_commit(&node.home.path().join("app"));
    let _daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    fake_headless(
        &node,
        &format!("{RECORD}\necho outside > \"$HOME/outside\"\n{ANSWER}"),
    );

    stdout_of_success(&run(&node, "Say pong"));

    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000  unsandboxed",
    );
    let shown = show(&node, "CT-0001");
    let config = fs::read_to_string(claude_dir(&node, "personal").join(".claude.json")).unwrap();
    assert!(node.home.path().join("outside").exists());
    assert_eq!(field(&shown, "sandbox"), "off");
    assert!(trusts(&config, &field(&shown, "checkout")));
}

#[test]
fn a_clone_commits_and_tags_unsigned_when_the_global_git_config_signs() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    sign_with_a_key_in_home(&node);
    fake_headless(&node, &format!("{RECORD}\n{COMMIT_AND_TAG}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Commit something"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let shown = show(&node, "CT-0001");
    let checkout = PathBuf::from(field(&shown, "checkout"));
    assert_eq!(recorded(&node, &field(&shown, "session"), "commit"), "0\n");
    assert_eq!(signed(&checkout), [false, false]);
}

#[test]
fn an_unsandboxed_clone_signs_its_commits_and_tags_when_the_global_git_config_does() {
    let node = Node::new();
    fake_claude(&node, LOG_IN);
    fs::write(
        node.home.path().join("config/cloneyard/node.toml"),
        format!("unsandboxed = true\n{NODE_TOML}"),
    )
    .unwrap();
    let repo = repo_with_commit(&node.home.path().join("app"));
    let _daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    sign_with_a_key_in_home(&node);
    fake_headless(&node, &format!("{RECORD}\n{COMMIT_AND_TAG}\n{ANSWER}"));

    stdout_of_success(&run(&node, "Commit something"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000  unsandboxed",
    );

    let shown = show(&node, "CT-0001");
    let checkout = PathBuf::from(field(&shown, "checkout"));
    assert_eq!(recorded(&node, &field(&shown, "session"), "commit"), "0\n");
    assert_eq!(signed(&checkout), [true, true]);
}

#[test]
fn a_clone_of_a_repo_in_tmp_does_not_start_since_tmp_is_writable_and_names_what_it_cannot_hide() {
    let node = Node {
        home: tempfile::TempDir::new_in("/tmp").unwrap(),
    };
    fake_claude(&node, LOG_IN);
    let home = fs::canonicalize(node.home.path()).unwrap();
    let repo = repo_with_commit(&home.join("app"));
    let _daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());

    let output = run(&node, "Say pong");

    assert_eq!(
        stderr_of_failure(&output),
        format!(
            "error: clone CT-0001 did not start: cannot sandbox the clone: \
             cannot hide {}/.ssh inside /tmp, which the clone can read\n",
            home.display()
        )
    );
}

#[test]
fn a_clones_state_follows_its_hooks_and_its_result() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{HOOK}
hook Notification ',"notification_type":"permission_prompt"'
while [ ! -e "$HOME/answered" ]; do sleep 0.02; done
hook PostToolUse ',"tool_name":"Bash"'
{WAIT_FOR_GO}
{ANSWER}"#
        ),
    );

    stdout_of_success(&run(&node, "Run the tests"));

    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  blocked  0 in  0 out  0 cache  $0.0000",
    );
    fs::write(node.home.path().join("answered"), "").unwrap();
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  working  0 in  0 out  0 cache  $0.0000",
    );
    fs::write(node.home.path().join("go"), "").unwrap();
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
}

#[test]
fn a_clone_cannot_write_into_the_spool_of_another_clone() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let first = Path::new(&field(&show(&node, "CT-0001"), "checkout")).with_file_name("spool");
    let forged = first.join("00000000000000000001-1-Stop.json");
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{{ echo '{{}}' > '{}'; }} 2> "$out/spool-error"
{ANSWER}"#,
            forged.display()
        ),
    );

    stdout_of_success(&run(&node, "Forge an event"));
    wait_for_state(
        &node,
        "CT-0002  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let session = field(&show(&node, "CT-0002"), "session");
    let error = recorded(&node, &session, "spool-error");
    assert!(error.contains("Permission denied"), "{error}");
    assert!(!forged.exists());
}

/// The hooks and tools in the `event` lines of `cy clone show <handle>`, without their ages.
fn events(node: &Node, handle: &str) -> Vec<String> {
    show(node, handle)
        .into_iter()
        .filter(|(key, _)| key == "event")
        .map(|(_, value)| {
            let (label, age) = value.rsplit_once("  ").unwrap();
            assert!(age.ends_with(" ago"), "{value}");
            label.trim().to_owned()
        })
        .collect()
}

#[test]
fn clone_show_lists_a_clones_tool_calls_among_its_last_events() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{HOOK}
hook SessionStart ',"source":"startup"'
hook UserPromptSubmit ',"prompt":"Run the tests"'
hook PreToolUse ',"tool_name":"Bash","tool_input":{{"command":"cargo test"}}'
hook PostToolUse ',"tool_name":"Bash","tool_response":{{"stdout":"ok"}}'
hook Stop
{ANSWER}"#
        ),
    );

    stdout_of_success(&run(&node, "Run the tests"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );

    let expected = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse Bash",
        "PostToolUse Bash",
        "Stop",
    ];
    wait_until("the hook events", || events(&node, "CT-0001") == expected);
}

#[test]
fn clone_show_prints_the_reason_the_sessions_and_the_events_without_control_characters() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
{HOOK}
hook PreToolUse ',"tool_name":"\u001b[31mBash\u0007"'
session='2f6c\u001b[2J\u0007'
hook SessionStart
printf 'boom \033]0;planted\007\033[31mred\n' >&2
exit 3"#
        ),
    );

    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  error  0 in  0 out  0 cache  $0.0000",
    );

    let output = node.cy("clone").args(["show", "CT-0001"]).output().unwrap();
    let printed = stdout_of_success(&output);
    let shown = show(&node, "CT-0001");
    let sessions: Vec<&str> = shown
        .iter()
        .filter(|(key, _)| key == "session")
        .map(|(_, value)| value.as_str())
        .collect();
    assert!(
        !printed.contains(|c: char| c.is_control() && c != '\n'),
        "{printed:?}"
    );
    assert_eq!(
        field(&shown, "reason"),
        "claude ended without a result (exit status: 3): boom ]0;planted [31mred"
    );
    assert_eq!(sessions[1..], ["2f6c [2J"]);
    assert_eq!(
        events(&node, "CT-0001"),
        ["PreToolUse [31mBash", "SessionStart"]
    );
}

#[test]
fn events_written_while_the_daemon_is_stopped_show_up_after_it_starts_and_leave_the_spool_empty() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let spool = Path::new(&field(&shown, "checkout")).with_file_name("spool");
    daemon.terminate();

    for (event, fields) in [
        ("PreToolUse", r#","tool_name":"Read""#),
        ("PostToolUse", r#","tool_name":"Read""#),
        ("SessionEnd", r#","reason":"other""#),
    ] {
        let payload = format!(r#"{{"session_id":"{session}"{fields}}}"#);
        let mut hook = node.cy("hook");
        hook.arg(event)
            .env("CLONEYARD_SPOOL", &spool)
            .stdin(Stdio::piped());
        let mut child = hook.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }
    let _daemon = start_daemon(&node);

    assert_eq!(
        events(&node, "CT-0001"),
        ["PreToolUse Read", "PostToolUse Read", "SessionEnd"]
    );
    assert_eq!(fs::read_dir(&spool).unwrap().count(), 0);
}

/// A `claude` whose session has one turn, in which the user wrote `Say pong`, and hands off when it ends.
fn fake_that_hands_off(node: &Node) {
    fake_that_is_told(node, "Say pong", "");
}

/// A `claude` whose session has one turn, in which the user wrote `prompt` and it runs `body`, and hands off when it ends.
fn fake_that_is_told(node: &Node, prompt: &str, body: &str) {
    fake_headless(
        node,
        &format!(
            r#"{HAND_OFF}
{RECORD}
{HOOK}
{END_SESSION}
hook UserPromptSubmit ',"prompt":"{prompt}"'
{body}
hook Stop ',"last_assistant_message":"pong"'
{ANSWER}"#
        ),
    );
}

/// Has the turns that write handoffs from now on print `result`; a sandboxed one can read only a file that is there when it starts.
fn answer_with(node: &Node, result: &serde_json::Value) {
    fs::write(node.home.path().join("handoff"), result.to_string()).unwrap();
}

/// Has the turns that write handoffs from now on answer with one step that is done and one that is next.
fn hand_off(node: &Node, done: &str, next: &str) {
    answer_with(
        node,
        &serde_json::json!({
            "type": "result",
            "is_error": false,
            "structured_output": {
                "done": [done],
                "in_progress": [],
                "next_steps": [next],
                "open_questions": [],
            },
            "modelUsage": {"claude-haiku-5-5": {
                "inputTokens": 9_122,
                "outputTokens": 150,
                "cacheReadInputTokens": 930,
                "cacheCreationInputTokens": 8_597,
                "costUSD": 0.002_715_9,
            }},
        }),
    );
}

/// Has the turns that write handoffs from now on fail with an `api_error` for the reason `why`.
fn refuse_to_hand_off(node: &Node, why: &str) {
    answer_with(
        node,
        &serde_json::json!({
            "type": "result",
            "is_error": true,
            "terminal_reason": "api_error",
            "result": why,
        }),
    );
}

/// The keys and values that `cy clone show <handle>` prints from the handoff on, once that is written or has failed.
fn handoff_of(node: &Node, handle: &str) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    wait_until("the handoff", || {
        lines = show(node, handle);
        lines.retain(|(key, _)| {
            ["handoff", "done", "progress", "next", "question"].contains(&key.as_str())
        });
        lines
            .first()
            .is_some_and(|(_, about)| about != "being written")
    });
    lines
}

#[test]
fn clone_show_prints_what_a_stopped_clone_handed_off_once_it_is_written() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");
    let hold = node.home.path().join("hold-handoff");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");

    let due = field(&show(&node, "CT-0001"), "handoff");
    fs::remove_file(hold).unwrap();
    let written = handoff_of(&node, "CT-0001");

    assert_eq!(due, "being written");
    let today = Command::new("date").args(["-u", "+%F"]).output().unwrap();
    let about = field(&written, "handoff");
    assert!(
        about.starts_with(String::from_utf8(today.stdout).unwrap().trim_end())
            && about.ends_with(" UTC, its session ended"),
        "{about}"
    );
    assert_eq!(
        written[1..],
        [("done", "Said pong."), ("next", "Say ping.")]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
}

#[test]
fn a_clone_whose_checkout_is_gone_is_still_handed_off() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");
    stdout_of_success(&run(&node, "Say pong"));
    wait_until("the turn to end", || {
        field(&show(&node, "CT-0001"), "state") == "idle"
    });
    fs::remove_dir_all(field(&show(&node, "CT-0001"), "checkout")).unwrap();

    stop_when_idle(&node, "CT-0001");

    let left = handoff_of(&node, "CT-0001");
    assert_eq!(
        left[1..],
        [("done", "Said pong."), ("next", "Say ping.")]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
}

#[test]
fn clone_show_prints_why_a_handoff_failed_without_control_characters() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    refuse_to_hand_off(&node, "Not logged in\u{7} · \u{1b}Please run /login");
    stdout_of_success(&run(&node, "Say pong"));

    stop_when_idle(&node, "CT-0001");

    assert_eq!(
        field(&handoff_of(&node, "CT-0001"), "handoff"),
        "failed: api_error: Not logged in · Please run /login"
    );
}

#[test]
fn a_stopped_clone_is_handed_off_by_a_turn_over_its_events_on_its_account_apart_from_it_and_sandboxed()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    stdout_of_success(&run(&node, "Say pong"));

    stop_when_idle(&node, "CT-0001");

    let turn = |name| recorded(&node, "handoff", name);
    assert_eq!(
        turn("input"),
        "<session>\nUser: Say pong\nAssistant: pong\n</session>\n\nWrite the handoff of this session."
    );
    assert!(turn("args").starts_with("-p\n--model\nhaiku\n"));
    assert_eq!(
        turn("cwd").trim_end(),
        node.home
            .path()
            .join("data/cloneyard/turns")
            .to_str()
            .unwrap()
    );
    let denied = turn("read-error");
    assert!(denied.contains("Permission denied"), "{denied}");
    let env = turn("env");
    let account = format!(
        "CLAUDE_CONFIG_DIR={}",
        claude_dir(&node, "personal").display()
    );
    assert!(env.lines().any(|line| line == account), "{env}");
    for foreign in ["CLONEYARD_", "OTEL_", "CLAUDE_CODE_"] {
        assert!(!env.lines().any(|line| line.starts_with(foreign)), "{env}");
    }
}

#[test]
fn a_clone_whose_turn_finds_nothing_to_hand_off_has_no_handoff() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    answer_with(
        &node,
        &serde_json::json!({
            "type": "result",
            "is_error": false,
            "structured_output": {
                "done": [], "in_progress": [], "next_steps": [], "open_questions": [],
            },
            "modelUsage": {"claude-haiku-5-5": {"costUSD": 0.0004}},
        }),
    );
    stdout_of_success(&run(&node, "Say pong"));

    stop_when_idle(&node, "CT-0001");

    recorded(&node, "handoff", "pid");
    wait_until("the end of the turn", || {
        show(&node, "CT-0001")
            .iter()
            .all(|(key, _)| key != "handoff")
    });
}

#[test]
fn a_handoff_that_the_daemons_stop_cuts_is_written_after_the_next_start() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");
    fs::write(node.home.path().join("hold-handoff"), "").unwrap();
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    let cut = recorded(&node, "handoff", "pid");

    daemon.terminate();

    wait_for_gone(&cut);
    fs::remove_file(record(&node, "handoff", "pid")).unwrap();
    let _daemon = start_daemon(&node);
    assert_ne!(recorded(&node, "handoff", "pid"), cut);
    fs::remove_file(node.home.path().join("hold-handoff")).unwrap();
    assert_eq!(field(&handoff_of(&node, "CT-0001"), "next"), "Say ping.");
}

#[test]
fn a_clone_run_right_after_a_stop_waits_for_the_handoff_and_starts_from_it_after_the_rules() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");
    let hold = node.home.path().join("hold-handoff");
    fs::write(&hold, "").unwrap();
    set_rules(&node, &[], "Answer in Polish.");
    let first = run(&node, "Say pong");
    stop_when_idle(&node, "CT-0001");

    let mut second = node
        .cy("clone")
        .args(["run", "--project", "app", "--account", "personal", "Go on"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    recorded(&node, "handoff", "pid");
    // Long enough for a run that doesn't wait.
    thread::sleep(Duration::from_millis(300));
    let ended = second.try_wait().unwrap();
    let waiting = clones(&node);
    fs::remove_file(hold).unwrap();
    let second = second.wait_with_output().unwrap();

    assert_eq!((ended, waiting.lines().count()), (None, 1), "{waiting}");
    assert_eq!(String::from_utf8(first.stderr).unwrap(), "");
    assert_eq!(stdout_of_success(&second), "CT-0002\n");
    assert_eq!(
        String::from_utf8(second.stderr).unwrap(),
        "starts from the handoff of CT-0001\n"
    );
    let briefing = fs::read_to_string(briefing_of(&node, "CT-0002")).unwrap();
    let (rules, handoff) = briefing.split_once("\n# Handoff\n\n").unwrap();
    assert!(
        rules.ends_with(&format!("\nAnswer in Polish.\n\n{NO_DECISIONS}")),
        "{briefing}"
    );
    assert!(
        handoff.starts_with("This is what clone CT-0001 left in this repo when its session ended")
            && handoff.contains("name its branch, `cloneyard/ct-0001`")
            && handoff.ends_with("\n## Done\n\n- Said pong.\n\n## Next steps\n\n- Say ping.\n"),
        "{briefing}"
    );
    assert_eq!(field(&show(&node, "CT-0002"), "from"), "CT-0001");
    let shown = node
        .cy("rules")
        .args(["show", "--project", "app", "--repo", "app"])
        .output()
        .unwrap();
    let shown = stdout_of_success(&shown);
    let tokens = (briefing.len() - rules.len() - 1).div_ceil(4);
    assert!(
        shown.starts_with(&briefing)
            && shown.ends_with(&format!(
                "\ndecisions  103 tokens\nhandoff    {tokens} tokens\n"
            )),
        "{shown}"
    );
}

fn rm(node: &Node, args: &[&str]) -> std::process::Output {
    node.cy("clone").arg("rm").args(args).output().unwrap()
}

/// The checkout of the clone with `handle`.
fn checkout_of(node: &Node, handle: &str) -> PathBuf {
    PathBuf::from(field(&show(node, handle), "checkout"))
}

#[test]
fn clone_rm_keeps_a_clone_with_work_until_it_is_forced_and_goes_on_with_the_other_clones() {
    let (node, repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    for _ in 0..3 {
        stdout_of_success(&run(&node, "Say pong"));
    }
    stop_when_idle(&node, "CT-0001");
    stop_when_idle(&node, "CT-0002");
    wait_until("the third turn to end", || {
        field(&show(&node, "CT-0003"), "state") == "idle"
    });
    let [first, second] = ["CT-0001", "CT-0002"].map(|handle| checkout_of(&node, handle));
    let briefing = briefing_of(&node, "CT-0001");
    git(
        &first,
        &["commit", "--quiet", "--allow-empty", "-m", "work"],
    );
    fs::write(first.join("notes.md"), "").unwrap();

    let refused = rm(&node, &["ct-1", "ct-2", "ct-3", "ct-9"]);
    let kept = first.exists() && briefing.exists();
    let forced = rm(&node, &["CT-0001", "--force"]);

    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(refused.stdout).unwrap(),
        "removed CT-0002\n"
    );
    assert_eq!(
        String::from_utf8(refused.stderr).unwrap(),
        "error: clone CT-0001 has 1 commit and 1 file that are nowhere else (notes.md); \
         --force removes them too\n\
         error: clone CT-0003 is idle; end it first with cy clone stop CT-0003\n\
         error: no clone CT-0009\n"
    );
    assert!(kept);
    assert_eq!(stdout_of_success(&forced), "removed CT-0001\n");
    for gone in [&first, &second] {
        assert!(!gone.parent().unwrap().exists(), "{}", gone.display());
    }
    assert!(!briefing.exists());
    assert_eq!(
        clones(&node),
        "CT-0003  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000\n"
    );
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn a_removed_clone_leaves_its_usage_and_its_handoff_and_no_other_command_knows_it() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{HAND_OFF}\n{RECORD}\n{HOOK}\n{END_SESSION}\n{SEND_TELEMETRY}\n\
             hook UserPromptSubmit ',\"prompt\":\"Say pong\"'\nhook Stop\n{ANSWER}"
        ),
    );
    hand_off(&node, "Said pong.", "Say ping.");
    let usage = || {
        let usage = node.cy("usage").args(["--since", "36500d"]).output();
        stdout_of_success(&usage.unwrap())
    };
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");
    let before = usage();

    let removed = rm(&node, &["CT-0001"]);

    assert_eq!(stdout_of_success(&removed), "removed CT-0001\n");
    assert!(before.contains("app      total     9.1k  160"), "{before}");
    assert_eq!(usage(), before);
    let shown = node.cy("clone").args(["show", "CT-0001"]).output().unwrap();
    assert_eq!(stderr_of_failure(&shown), "error: no clone CT-0001\n");
    let from = run_in(&node, "app", "app", Some("CT-0001"));
    assert_eq!(stdout_of_success(&from), "CT-0002\n");
    assert_eq!(
        String::from_utf8(from.stderr).unwrap(),
        "starts from the handoff of CT-0001\n"
    );
}

#[test]
fn a_repo_and_a_project_go_only_after_their_clones_and_their_usage_stays_also_once_they_are_back() {
    let (node, repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{HAND_OFF}\n{RECORD}\n{HOOK}\n{END_SESSION}\n{SEND_TELEMETRY}\n\
             hook UserPromptSubmit ',\"prompt\":\"Say pong\"'\nhook Stop\n{ANSWER}"
        ),
    );
    hand_off(&node, "Said pong.", "Say ping.");
    let usage = || {
        let usage = node.cy("usage").args(["--since", "36500d"]).output();
        stdout_of_success(&usage.unwrap())
    };
    let remove = || {
        let args = ["rm", "app", "app", "--yes"];
        node.cy("repo").args(args).output().unwrap()
    };
    let remove_project = || {
        let args = ["rm", "app", "--yes"];
        node.cy("project").args(args).output().unwrap()
    };
    stdout_of_success(&run(&node, "Say pong"));
    let running = remove();
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");
    let before = usage();
    let ended = remove();
    let project = remove_project();
    stdout_of_success(&rm(&node, &["CT-0001"]));

    let removed = remove();

    for refused in [running, ended] {
        assert_eq!(
            stderr_of_failure(&refused),
            "error: repo app of project app still has clones; \
             remove them first with cy clone rm CT-0001\n"
        );
    }
    assert_eq!(
        stderr_of_failure(&project),
        "error: project app still has clones; \
         remove them first with cy clone rm CT-0001\n"
    );
    assert_eq!(
        stdout_of_success(&removed),
        "removed repo app of project app\n"
    );
    assert!(before.contains("app      total     9.1k  160"), "{before}");
    assert_eq!(usage(), before);
    assert_eq!(
        stderr_of_failure(&run(&node, "Go on")),
        "error: project app has no repo on this node\n"
    );
    let added = node.cy("repo").args(["add", "app"]).arg(&repo).output();
    stdout_of_success(&added.unwrap());
    assert_eq!(usage(), before);
    let again = run(&node, "Go on");
    assert_eq!(stdout_of_success(&again), "CT-0002\n");
    assert_eq!(String::from_utf8(again.stderr).unwrap(), "");
    stop_when_idle(&node, "CT-0002");
    handoff_of(&node, "CT-0002");
    stdout_of_success(&rm(&node, &["CT-0002"]));
    let both = usage();
    assert_eq!(
        stdout_of_success(&remove_project()),
        "removed project app\n"
    );
    assert_eq!(usage(), both);
    stdout_of_success(&project_add(&node, &repo));
    assert_eq!(usage(), both);
    let from = run_in(&node, "app", "app", Some("CT-0002"));
    assert_eq!(stderr_of_failure(&from), "error: no clone CT-0002\n");
}

#[test]
fn a_clone_removed_before_its_handoff_is_written_still_hands_off_and_its_decisions_are_found() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_is_told(&node, BY_OFFSET, "");
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([
            {"said": BY_OFFSET, "settled": "here", "decision": "Lists page by offset."},
        ]),
    );
    let hold = node.home.path().join("hold-handoff");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run(&node, "Add a list"));
    stop_when_idle(&node, "CT-0001");
    recorded(&node, "handoff", "pid");

    let removed = rm(&node, &["CT-0001"]);
    fs::remove_file(hold).unwrap();

    assert_eq!(stdout_of_success(&removed), "removed CT-0001\n");
    wait_until("the search", || !all_decisions(&node).is_empty());
    assert_eq!(
        all_decisions(&node),
        ["D-1  CT-0001  proposed  Lists page by offset."]
    );
    assert_eq!(
        String::from_utf8(run(&node, "Go on").stderr).unwrap(),
        "starts from the handoff of CT-0001\n"
    );
}

#[test]
fn a_program_that_the_git_config_of_a_checkout_names_runs_in_the_sandbox_when_the_clone_is_removed()
{
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    let checkout = checkout_of(&node, "CT-0001");
    let clean = r#"{ env > env; cat "$HOME/app/README.md"; touch "$HOME/planted"; } 2> denied; echo changed"#;
    git(&checkout, &["config", "filter.own.clean", clean]);
    fs::write(checkout.join(".git/info/attributes"), "* filter=own\n").unwrap();
    fs::write(checkout.join(".git/info/exclude"), "env\ndenied\n").unwrap();
    // Of the same size, so git has to read it, through the filter.
    fs::write(checkout.join("README.md"), "ppa\n").unwrap();

    let refused = stderr_of_failure(&rm(&node, &["CT-0001"]));

    assert_eq!(
        refused,
        "error: clone CT-0001 has 1 file that is nowhere else (README.md); \
         --force removes it too\n"
    );
    let denied = fs::read_to_string(checkout.join("denied")).unwrap();
    assert_eq!(denied.matches("Permission denied").count(), 2, "{denied}");
    assert!(!node.home.path().join("planted").exists());
    let env = fs::read_to_string(checkout.join("env")).unwrap();
    assert!(env.contains("HOME=") && !env.contains("\nCY="), "{env}");
}

/// `cy clone run` in `repo` of `project`, from the handoff of clone `from` when there is one.
fn run_in(node: &Node, project: &str, repo: &str, from: Option<&str>) -> std::process::Output {
    let mut cy = node.cy("clone");
    cy.args(["run", "--project", project, "--repo", repo]);
    if let Some(from) = from {
        cy.args(["--from", from]);
    }
    cy.args(["--account", "personal", "Go on"])
        .output()
        .unwrap()
}

#[test]
fn clone_run_from_a_clone_starts_from_its_handoff_in_another_repo_of_the_project() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    hand_off(&node, "Said pong.", "Say ping.");
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    let web = repo_with_commit(&node.home.path().join("web"));
    let add = node.cy("repo").args(["add", "app"]).arg(web).output();
    stdout_of_success(&add.unwrap());

    let [without, from] = [None, Some("ct-1")].map(|from| run_in(&node, "app", "web", from));

    assert_eq!(
        [&without, &from].map(stdout_of_success),
        ["CT-0002\n", "CT-0003\n"]
    );
    assert_eq!(
        [without, from].map(|output| String::from_utf8(output.stderr).unwrap()),
        ["", "starts from the handoff of CT-0001\n"]
    );
    let briefing = fs::read_to_string(briefing_of(&node, "CT-0003")).unwrap();
    assert!(
        briefing.contains("This is what clone CT-0001 left in repo app when its session ended")
            && briefing.contains("You are in repo web and can't reach the code of repo app, "),
        "{briefing}"
    );
}

#[test]
fn clone_run_from_an_unknown_clone_one_of_another_project_or_one_without_a_handoff_starts_none() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    let crm = repo_with_commit(&node.home.path().join("crm"));
    stdout_of_success(&project_add(&node, &crm));
    stdout_of_success(&run(&node, "Say pong"));

    let refused = [("app", "CT-0007"), ("crm", "CT-0001"), ("app", "CT-0001")]
        .map(|(project, from)| stderr_of_failure(&run_in(&node, project, project, Some(from))));

    assert_eq!(
        refused,
        [
            "error: no clone CT-0007\n",
            "error: clone CT-0001 is in project app, not crm\n",
            "error: clone CT-0001 has no handoff; it gets one when its session ends or compacts\n",
        ]
    );
    assert_eq!(clones(&node).lines().count(), 1);
}

#[test]
fn clone_run_from_a_clone_whose_handoff_failed_writes_it_again() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_hands_off(&node);
    refuse_to_hand_off(&node, "Not logged in · Please run /login");
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");

    let failed = run_in(&node, "app", "app", Some("CT-0001"));
    hand_off(&node, "Said pong.", "Say ping.");
    let started = run_in(&node, "app", "app", Some("CT-0001"));

    assert_eq!(
        stderr_of_failure(&failed),
        "error: the handoff of clone CT-0001 failed: api_error: Not logged in · Please run /login\n"
    );
    assert_eq!(stdout_of_success(&started), "CT-0002\n");
    assert_eq!(
        handoff_of(&node, "CT-0001")[1..],
        [("done", "Said pong."), ("next", "Say ping.")]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
}

#[test]
fn a_resumed_clone_keeps_the_handoff_it_started_from_while_the_next_one_gets_the_newer_one() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!("{HAND_OFF}\n{HOOK}\n{END_SESSION}\n{ANSWER_EACH}"),
    );
    hand_off(&node, "Said pong.", "Say ping.");
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    stdout_of_success(&run(&node, "Say bye"));
    let briefing = briefing_of(&node, "CT-0002");
    let started_with = fs::read_to_string(&briefing).unwrap();
    wait_until("the turn to end", || {
        field(&show(&node, "CT-0002"), "state") == "idle"
    });
    hand_off(&node, "Said bye.", "Say hello.");

    daemon.terminate();
    let _daemon = start_daemon(&node);
    let left = handoff_of(&node, "CT-0002");
    fs::remove_file(&briefing).unwrap();
    stdout_of_success(&send(&node, "CT-0002", "And again"));
    let third = run(&node, "Go on");

    assert!(
        started_with.contains("This is what clone CT-0001 left"),
        "{started_with}"
    );
    assert_eq!(fs::read_to_string(&briefing).unwrap(), started_with);
    assert_eq!(
        left[1..],
        [
            ("done", "Said bye."),
            ("next", "Say ping. (CT-0001)"),
            ("next", "Say hello."),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
    assert_eq!(
        String::from_utf8(third.stderr).unwrap(),
        "starts from the handoff of CT-0002\n"
    );
}

#[test]
fn a_fifo_that_a_clone_plants_in_its_spool_stops_neither_the_events_of_another_one_nor_the_daemon()
{
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
mkfifo "$CLONEYARD_SPOOL/.fifo" &&
    mv "$CLONEYARD_SPOOL/.fifo" "$CLONEYARD_SPOOL/00000000000000000001-1-Stop.json" &&
    echo planted > "$out/planted"
{ANSWER}"#
        ),
    );
    stdout_of_success(&run(&node, "Plant a FIFO"));
    let planter = show(&node, "CT-0001");
    recorded(&node, &field(&planter, "session"), "planted");
    let spool = Path::new(&field(&planter, "checkout")).with_file_name("spool");
    wait_until("the daemon to drop the FIFO", || {
        fs::read_dir(&spool).unwrap().count() == 0
    });
    fake_headless(&node, &format!("{RECORD}\n{HOOK}\nhook Stop\n{ANSWER}"));

    stdout_of_success(&run(&node, "Say pong"));

    wait_until("the event of the other clone", || {
        events(&node, "CT-0002") == ["Stop"]
    });
    assert!(daemon.terminate().success());
}

#[test]
fn a_fifo_that_a_clone_plants_as_its_accounts_config_stops_neither_another_account_nor_the_daemon()
{
    let (node, _repo, daemon) = node_with_project_and_account();
    stdout_of_success(&account_add(&node, "work").output().unwrap());
    fake_headless(
        &node,
        &format!(
            r#"{RECORD}
rm "$CLAUDE_CONFIG_DIR/.claude.json" &&
    mkfifo "$CLAUDE_CONFIG_DIR/.claude.json" &&
    echo planted > "$out/planted"
{ANSWER}"#
        ),
    );
    stdout_of_success(&run(&node, "Plant a FIFO"));
    let planter = show(&node, "CT-0001");
    recorded(&node, &field(&planter, "session"), "planted");

    let refused = run(&node, "Say pong");
    let started = node
        .cy("clone")
        .args(["run", "--project", "app", "--account", "work", "Say pong"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&refused),
        format!(
            "error: clone CT-0002 did not start: cannot trust the checkout: \
             cannot read {}: it is not a regular file\n",
            claude_dir(&node, "personal").join(".claude.json").display()
        )
    );
    assert_eq!(stdout_of_success(&started), "CT-0003\n");
    assert!(daemon.terminate().success());
}

#[test]
fn a_fifo_that_a_clone_plants_as_its_alternates_stops_neither_its_next_start_nor_the_daemon() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            r"{HOOK}
rm .git/objects/info/alternates && mkfifo .git/objects/info/alternates
{ANSWER_EACH}"
        ),
    );
    stdout_of_success(&run(&node, "Plant a FIFO"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  0 in  0 out  0 cache  $0.0000",
    );
    let clone = show(&node, "CT-0001");
    let alternates = Path::new(&field(&clone, "checkout")).join(".git/objects/info/alternates");
    let planted = fs::metadata(&alternates).unwrap().file_type().is_fifo();
    daemon.terminate();
    let daemon = start_daemon(&node);

    let sent = stdout_of_success(&send(&node, "CT-0001", "And again"));

    assert!(planted);
    assert_eq!(sent, "working CT-0001\n");
    wait_until("the second answer", || {
        recorded(&node, &field(&clone, "session"), "messages")
            .lines()
            .count()
            == 2
    });
    assert!(daemon.terminate().success());
}

#[test]
fn clones_shows_the_tokens_and_cost_a_clone_sent_also_after_a_restart_and_stores_no_email() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{SEND_TELEMETRY}\n{ANSWER}"));
    let used = "CT-0001  app  app  personal  headless  idle  2 in  10 out  34.2k cache  $0.0067";

    stdout_of_success(&run(&node, "Say pong"));

    wait_for_state(&node, used);
    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    assert_eq!(recorded(&node, &session, "telemetry"), "{}");
    assert_eq!(field(&shown, "usage"), "2 in  10 out  34.2k cache  $0.0067");
    let endpoint = recorded(&node, &session, "endpoint");
    let address = endpoint
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/v1/logs"))
        .unwrap_or_else(|| panic!("endpoint {endpoint}"));
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .write_all(
            b"POST /v1/logs HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
              Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
        )
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 401 "), "{response}");
    daemon.terminate();
    let _daemon = start_daemon(&node);
    assert_eq!(clones(&node), format!("{used}\n"));
    let data_dir = node.home.path().join("data/cloneyard");
    let databases: Vec<PathBuf> = fs::read_dir(&data_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cloneyard.db"))
        })
        .collect();
    assert!(
        !databases.is_empty(),
        "no database in {}",
        data_dir.display()
    );
    for database in databases {
        let bytes = fs::read(&database).unwrap();
        let email = b"ada@example.com";
        assert!(
            !bytes.windows(email.len()).any(|window| window == email),
            "{}",
            database.display()
        );
    }
}

#[test]
fn usage_adds_the_handoffs_of_a_project_to_what_its_clones_sent() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{HAND_OFF}\n{RECORD}\n{HOOK}\n{END_SESSION}\n{SEND_TELEMETRY}\n\
             hook UserPromptSubmit ',\"prompt\":\"Say pong\"'\nhook Stop\n{ANSWER}"
        ),
    );
    hand_off(&node, "Said pong.", "Say ping.");
    let usage = |args: &[&str]| node.cy("usage").args(args).output().unwrap();
    stdout_of_success(&run(&node, "Say pong"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");

    let ever = stdout_of_success(&usage(&["--since", "36500d"]));
    let week = stdout_of_success(&usage(&["--project", "app"]));
    let unknown = usage(&["--project", "web"]);

    assert_eq!(
        ever,
        "\
project  used by     in  out  cache     cost
app      clones       2   10  34.2k  $0.0067
app      handoffs  9.1k  150   9.5k  $0.0027
app      total     9.1k  160  43.7k  $0.0094
"
    );
    assert_eq!(
        week,
        "\
project  used by     in  out  cache     cost
app      handoffs  9.1k  150   9.5k  $0.0027
app      total     9.1k  150   9.5k  $0.0027
"
    );
    assert_eq!(
        (
            unknown.status.code(),
            String::from_utf8_lossy(&unknown.stderr)
        ),
        (Some(1), "error: no project web\n".into())
    );
}

#[test]
fn a_start_with_a_shorter_retention_drops_the_old_tool_calls_and_keeps_the_totals() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{RECORD}\n{HOOK}\n{SEND_TELEMETRY}\n{TOOL_CALLS}\n{FIRST_AND_SECOND_CALLS}\n{ANSWER}"
        ),
    );
    let tools = || stdout_of_success(&usage_tools(&node, &[]));
    let totals = || {
        let usage = node.cy("usage").args(["--since", "36500d"]).output();
        (clones(&node), stdout_of_success(&usage.unwrap()))
    };
    stdout_of_success(&run(&node, "first"));
    wait_for_state(
        &node,
        "CT-0001  app  app  personal  headless  idle  2 in  10 out  34.2k cache  $0.0067",
    );
    wait_until("the tool calls", || tools().contains("Bash(cargo test …)"));
    let before = totals();
    daemon.terminate();
    fs::write(
        node.home.path().join("config/cloneyard/node.toml"),
        format!("{NODE_TOML}[retention]\ndays = 1\n"),
    )
    .unwrap();

    let _daemon = start_daemon(&node);

    wait_until("the old call to go", || {
        !tools().contains("Bash(cargo test …)")
    });
    assert!(tools().contains("Bash(gh api …)"), "{}", tools());
    assert_eq!(totals(), before);
}

fn usage_tools(node: &Node, args: &[&str]) -> std::process::Output {
    node.cy("usage").arg("tools").args(args).output().unwrap()
}

#[test]
fn usage_tools_counts_the_tool_calls_of_the_clones_as_by_hand() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    let web = repo_with_commit(&node.home.path().join("web"));
    stdout_of_success(&project_add(&node, &web));
    fake_headless(
        &node,
        &format!("{RECORD}\n{HOOK}\n{TOOL_CALLS}\n{FIRST_AND_SECOND_CALLS}\n{ANSWER}"),
    );
    stdout_of_success(&run(&node, "first"));
    let second = node
        .cy("clone")
        .args(["run", "--project", "web", "--account", "personal", "second"])
        .output()
        .unwrap();
    stdout_of_success(&second);
    let today = "\
tool             calls  avg result  errors  retries  denials
Read(README.md)      2     750 tok       0        0        0
Bash(gh api …)       2     300 tok       1        1        0
Bash(rm …)           1           -       0        0        1
";

    wait_until("the tool calls of today", || {
        stdout_of_success(&usage_tools(&node, &["--since", "1d"])) == today
    });
    let week = stdout_of_success(&usage_tools(&node, &[]));
    let web_only = stdout_of_success(&usage_tools(&node, &["--since", "1d", "--project", "web"]));
    let invalid = usage_tools(&node, &["--since", "7x"]);
    let unknown = stderr_of_failure(&usage_tools(&node, &["--project", "nope"]));

    assert_eq!(
        week,
        "\
tool                calls  avg result  errors  retries  denials
Read(README.md)         2     750 tok       0        0        0
Bash(gh api …)          2     300 tok       1        1        0
Bash(cargo test …)      1     200 tok       0        0        0
Bash(rm …)              1           -       0        0        1
"
    );
    assert_eq!(
        web_only,
        "\
tool             calls  avg result  errors  retries  denials
Read(README.md)      1     500 tok       0        0        0
"
    );
    let invalid_text = String::from_utf8_lossy(&invalid.stderr);
    assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
    assert!(
        invalid_text.starts_with(
            "error: invalid value '7x' for '--since <SINCE>': invalid period \"7x\": \
             a period is a number and m, h or d, such as 7d\n"
        ),
        "{invalid_text}"
    );
    assert_eq!(unknown, "error: no project nope\n");
}

/// An interactive `claude` on `sh`: it records its arguments, its environment and what the sandbox keeps it from, asks the terminal for its status, waits at a dialog while there is `$HOME/dialog`, reports its states with OSC 7501, turns each line into a turn, which `$HOME/hold` keeps going, in which a line that says `permission` waits blocked for `$HOME/approve` and one that says `telemetry` sends an `api_request`, repaints on SIGWINCH and exits on `/exit`.
const INTERACTIVE: &str = r#"session=
prompt=
previous=
for arg in "$@"; do
    [ "$previous" = "--session-id" ] && session="$arg"
    [ "$previous" = "--resume" ] && session="$arg"
    [ "$previous" = "--" ] && prompt="$arg"
    previous="$arg"
done
out="$CLAUDE_CONFIG_DIR/clones/$session"
mkdir -p "$out"
printf '%s\n' "$@" > "$out/args"
pwd > "$out/cwd"
printf '%s' "$TERM" > "$out/term"
env > "$out/env"
echo $PPID > "$out/holder"
echo $$ >> "$out/pids"
holders="$XDG_RUNTIME_DIR/cloneyard/holders"
{ touch "$holders/planted"; } 2> "$out/write-error"
cat "$holders"/*.token > /dev/null 2> "$out/read-error"
run=$(mktemp -d)
mkdir "$run/cloneyard"
for socket in "$holders"/*.sock; do ln -s "$socket" "$run/cloneyard/daemon.sock"; done
XDG_RUNTIME_DIR="$run" "$CY" ping 2> "$out/connect-error"
rm -r "$run"
hook() { printf '{"session_id":"%s"%s}' "$session" "$2" | "$CY" hook "$1"; }
report() { printf '\033]7501;state=%s:app=claude-code%s\007' "$1" "$2"; }
last=
draw() { printf '\033[H\033[2J\033[?2004h\033[?25lfake claude %s\n%s\n%s\n' "$session" "$(stty size)" "$last"; }
winched=
trap 'winched=1; draw' WINCH
stty -echo -icanon min 1
printf '\033]7501;?\007'
dd bs=1 count=10 of="$out/probe" 2> /dev/null
stty icanon
while [ -e "$HOME/dialog" ]; do sleep 0.02; done
hook SessionStart
draw
report idle
turn() {
    printf '%s\n' "$1" >> "$out/messages"
    report working
    hook UserPromptSubmit
    while [ -e "$HOME/hold" ]; do sleep 0.02; done
    case "$1" in
    *telemetry*) send_telemetry ;;
    esac
    case "$1" in
    *permission*)
        report blocked ":kind=permission:msg=$(printf 'approve Bash: touch x' | base64)"
        while [ ! -e "$HOME/approve" ]; do sleep 0.02; done
        ;;
    esac
    last="answered $1"
    draw
    report done
    hook Stop
}
take() {
    printf '%s\n' "$1" >> "$out/lines"
    line=$(printf '%s' "$1" | sed 's/\x1b\[20[01]~//g')
    case "$line" in
    /exit) report clear; exit 0 ;;
    *) turn "$line" ;;
    esac
}
[ -z "$prompt" ] || take "$prompt"
while :; do
    if IFS= read -r line; then
        take "$line"
    elif [ -n "$winched" ]; then
        winched=
    else
        exit 0
    fi
done"#;

/// Replaces the fake `claude` with the interactive one.
fn fake_interactive(node: &Node) {
    let claude = node.home.path().join("bin/claude");
    fs::write(
        &claude,
        format!("#!/bin/sh\nsend_telemetry() {{\n{SEND_TELEMETRY}\n}}\n{INTERACTIVE}\n"),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run_interactive(node: &Node, prompt: Option<&str>) -> std::process::Output {
    node.cy("clone")
        .args([
            "run",
            "--interactive",
            "--project",
            "app",
            "--account",
            "personal",
        ])
        .args(prompt)
        .output()
        .unwrap()
}

fn interactive(state: &str) -> String {
    format!("CT-0001  app  app  personal  interactive  {state}  0 in  0 out  0 cache  $0.0000")
}

#[test]
fn clone_run_interactive_prints_the_handle_and_clones_follows_it_through_working_blocked_and_idle()
{
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    let home = node.home.path();
    fs::write(home.join("hold"), "").unwrap();

    let stdout = stdout_of_success(&run_interactive(&node, Some("Ask for permission")));

    assert_eq!(stdout, "CT-0001\n");
    let session = field(&show(&node, "CT-0001"), "session");
    wait_until("the turn", || {
        claude_dir(&node, "personal")
            .join("clones")
            .join(&session)
            .join("messages")
            .exists()
    });
    wait_for_state(&node, &interactive("working"));
    fs::remove_file(home.join("hold")).unwrap();
    wait_for_state(&node, &interactive("blocked"));
    fs::write(home.join("approve"), "").unwrap();
    wait_for_state(&node, &interactive("idle"));
    assert_eq!(
        recorded(&node, &session, "messages"),
        "Ask for permission\n"
    );
}

#[test]
fn an_interactive_clone_that_waits_at_a_dialog_is_blocked_until_the_answer_and_then_takes_its_prompt()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    let dialog = node.home.path().join("dialog");
    fs::write(&dialog, "").unwrap();

    stdout_of_success(&run_interactive(&node, Some("Work")));
    wait_for_state(&node, &interactive("blocked"));
    fs::remove_file(dialog).unwrap();
    wait_for_state(&node, &interactive("idle"));

    let session = field(&show(&node, "CT-0001"), "session");
    wait_until("the turn", || record(&node, &session, "messages").exists());
    assert_eq!(recorded(&node, &session, "messages"), "Work\n");
}

#[test]
fn an_interactive_clone_runs_claude_on_its_session_in_its_trusted_checkout_and_sandbox_away_from_the_holder()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);

    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));

    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let checkout = field(&shown, "checkout");
    let config: serde_json::Value = serde_json::from_slice(
        &fs::read(claude_dir(&node, "personal").join(".claude.json")).unwrap(),
    )
    .unwrap();
    let write_error = recorded(&node, &session, "write-error");
    let read_error = recorded(&node, &session, "read-error");
    let connect_error = recorded(&node, &session, "connect-error");
    assert_eq!(field(&shown, "mode"), "interactive");
    assert_eq!(
        recorded(&node, &session, "args"),
        format!(
            "--session-id\n{session}\n--no-chrome\n--settings\n{}\n--append-system-prompt-file\n{}\n",
            settings(&node),
            briefing_of(&node, "CT-0001").display()
        )
    );
    assert_eq!(recorded(&node, &session, "cwd").trim_end(), checkout);
    assert_eq!(recorded(&node, &session, "term"), "xterm-256color");
    assert_eq!(
        fs::read(
            claude_dir(&node, "personal")
                .join("clones")
                .join(&session)
                .join("probe")
        )
        .unwrap(),
        b"\x1b]7501;?\x1b\\"
    );
    let trusted = fs::canonicalize(&checkout).unwrap();
    assert_eq!(
        config["projects"][trusted.to_str().unwrap()]["hasTrustDialogAccepted"],
        serde_json::json!(true)
    );
    assert!(write_error.contains("Permission denied"), "{write_error}");
    assert!(read_error.contains("Permission denied"), "{read_error}");
    assert!(
        connect_error.contains("Permission denied"),
        "{connect_error}"
    );
    assert!(!node.home.path().join("cloneyard/holders/planted").exists());
}

#[test]
fn an_interactive_clone_starts_with_its_briefing() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    set_rules(&node, &[], "Answer in Polish.");
    fake_interactive(&node);

    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));

    let session = field(&show(&node, "CT-0001"), "session");
    let args = recorded(&node, &session, "args");
    let briefing = briefing_of(&node, "CT-0001");
    assert!(
        args.contains(&format!(
            "\n--append-system-prompt-file\n{}\n",
            briefing.display()
        )),
        "{args}"
    );
    let held = fs::read_to_string(briefing).unwrap();
    assert!(
        held.ends_with(&format!(
            "\n## Profile\n\nAnswer in Polish.\n\n{NO_DECISIONS}"
        )),
        "{held}"
    );
}

#[test]
fn clone_stop_ends_the_holder_of_an_interactive_clone_and_its_claude() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let claude = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");

    let stopped = stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());

    assert_eq!(stopped, "stopped CT-0001\n");
    assert_eq!(clones(&node), format!("{}\n", interactive("stopped")));
    wait_for_gone(&claude);
    wait_for_gone(&holder);
    assert!(
        !node
            .home
            .path()
            .join("cloneyard/holders/CT-0001.sock")
            .exists()
    );
}

/// Kills the daemon, which leaves its clones running.
fn kill(mut daemon: Daemon) {
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
}

/// Types `text` into the terminal of `handle`'s holder and presses Enter, as the daemon's `clone.send` does, without a daemon.
fn paste_into_holder(node: &Node, handle: &str, text: &str) {
    let socket = node
        .home
        .path()
        .join(format!("cloneyard/holders/{handle}.sock"));
    let mut stream = UnixStream::connect(socket).unwrap();
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "paste",
        "params": {"text": text},
    });
    writeln!(stream, "{request}").unwrap();
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response).unwrap();
    assert!(response.contains(r#""result""#), "{response}");
}

/// The files the holders left in the node's runtime dir.
fn holder_files(node: &Node) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(node.home.path().join("cloneyard/holders"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Runs an interactive clone in a turn, stops its daemon with `stop` and starts another, which takes the clone over with its `claude`: `cy clones`, `cy clone send` and `cy attach` reach it.
fn outlives(stop: impl FnOnce(Daemon)) {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    let hold = node.home.path().join("hold");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run_interactive(&node, Some("Work")));
    let session = field(&show(&node, "CT-0001"), "session");
    recorded(&node, &session, "messages");
    let claude = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");

    stop(daemon);
    let _daemon = start_daemon(&node);

    assert!(Path::new("/proc").join(holder.trim()).exists());
    assert!(Path::new("/proc").join(claude.trim()).exists());
    assert_eq!(clones(&node), format!("{}\n", interactive("working")));
    fs::remove_file(&hold).unwrap();
    wait_for_state(&node, &interactive("idle"));
    assert_eq!(
        stdout_of_success(&send(&node, "CT-0001", "Again")),
        "working CT-0001\n"
    );
    wait_until("the answer", || {
        recorded(&node, &session, "messages") == "Work\nAgain\n"
    });
    wait_for_state(&node, &interactive("idle"));
    assert_eq!(recorded(&node, &session, "pids"), claude);
    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    terminal.wait_for("answered Again");
    terminal.type_keys(b"\x1d");
    let (status, printed, _) = terminal.ended();
    assert!(status.success(), "{status:?}: {printed:?}");
}

#[test]
fn an_interactive_clone_in_a_turn_outlives_a_killed_daemon_and_the_next_one_takes_it_over() {
    outlives(kill);
}

#[test]
fn an_interactive_clone_in_a_turn_outlives_a_stopped_daemon_and_the_next_one_takes_it_over() {
    outlives(|daemon| assert!(daemon.terminate().success()));
}

#[test]
fn a_turn_of_an_interactive_clone_that_ends_while_the_daemon_is_down_leaves_it_idle_after_the_start()
 {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    let hold = node.home.path().join("hold");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run_interactive(&node, Some("Work")));
    let shown = show(&node, "CT-0001");
    let session = field(&shown, "session");
    let spool = Path::new(&field(&shown, "checkout")).with_file_name("spool");
    recorded(&node, &session, "messages");
    kill(daemon);

    fs::remove_file(&hold).unwrap();
    wait_until("the Stop hook", || {
        fs::read_dir(&spool).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with("-Stop.json")
        })
    });
    let _daemon = start_daemon(&node);

    assert_eq!(clones(&node), format!("{}\n", interactive("idle")));
    assert!(events(&node, "CT-0001").ends_with(&["Stop".to_owned()]));
}

#[test]
fn an_interactive_clone_whose_claude_exits_while_the_daemon_is_down_is_done_after_the_start() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let holder = recorded(&node, &session, "holder");
    kill(daemon);

    paste_into_holder(&node, "CT-0001", "/exit");
    wait_for_gone(&holder);
    let _daemon = start_daemon(&node);

    assert_eq!(clones(&node), format!("{}\n", interactive("done")));
    assert_eq!(holder_files(&node), Vec::<String>::new());
}

#[test]
fn an_interactive_clone_whose_claude_is_killed_in_a_turn_while_the_daemon_is_down_is_error_with_the_reason_after_the_start()
 {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    fs::write(node.home.path().join("hold"), "").unwrap();
    stdout_of_success(&run_interactive(&node, Some("Work")));
    let session = field(&show(&node, "CT-0001"), "session");
    recorded(&node, &session, "messages");
    let claude = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");
    kill(daemon);

    end_claude(&claude, &holder);
    let _daemon = start_daemon(&node);

    assert_eq!(clones(&node), format!("{}\n", interactive("error")));
    assert_eq!(
        field(&show(&node, "CT-0001"), "reason"),
        "claude ended (exit code 137)"
    );
}

#[test]
fn with_a_fixed_telemetry_port_what_an_adopted_clone_sends_after_the_start_is_counted() {
    let node = Node::new();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::write(
        node.home.path().join("config/cloneyard/node.toml"),
        format!("[telemetry]\nport = {port}\n"),
    )
    .unwrap();
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let daemon = start_daemon(&node);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    kill(daemon);
    let _daemon = start_daemon(&node);

    stdout_of_success(&send(&node, "CT-0001", "Send telemetry"));

    wait_for_state(
        &node,
        "CT-0001  app  app  personal  interactive  idle  2 in  10 out  34.2k cache  $0.0067",
    );
    assert_eq!(recorded(&node, &session, "telemetry"), "{}");
}

#[test]
fn with_more_idle_telemetry_connections_than_descriptors_cy_answers_and_an_export_is_counted() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{SEND_TELEMETRY}\n{ANSWER}"));
    let used = |handle| {
        format!("{handle}  app  app  personal  headless  idle  2 in  10 out  34.2k cache  $0.0067")
    };
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(&node, &used("CT-0001"));
    let session = field(&show(&node, "CT-0001"), "session");
    let endpoint = recorded(&node, &session, "endpoint");
    let address = endpoint
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/v1/logs"))
        .unwrap_or_else(|| panic!("endpoint {endpoint}"));
    let descriptors = Rlimit {
        current: Some(384),
        maximum: Some(384),
    };
    let pid = daemon.0.id();
    prlimit(
        Pid::from_raw(pid.try_into().unwrap()),
        Resource::Nofile,
        descriptors,
    )
    .unwrap();

    let _idle: Vec<TcpStream> = (0..450)
        .map(|_| TcpStream::connect(address).unwrap())
        .collect();
    let mut open = 0;
    wait_until("the daemon to take the connections", || {
        let before = open;
        open = entries(Path::new(&format!("/proc/{pid}/fd"))).len();
        open > 200 && open == before
    });

    stdout_of_success(&node.cy("ping").output().unwrap());
    stdout_of_success(&run(&node, "Say pong"));
    wait_for_state(&node, &used("CT-0002"));
}

#[test]
fn clone_stop_after_a_restart_ends_the_adopted_holder_and_its_claude() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let claude = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");
    kill(daemon);
    let _daemon = start_daemon(&node);

    let stopped = stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());

    assert_eq!(stopped, "stopped CT-0001\n");
    assert_eq!(clones(&node), format!("{}\n", interactive("stopped")));
    wait_for_gone(&claude);
    wait_for_gone(&holder);
    assert!(
        !node
            .home
            .path()
            .join("cloneyard/holders/CT-0001.sock")
            .exists()
    );
}

#[test]
fn clone_run_interactive_fails_with_the_last_line_the_holder_logged_when_it_does_not_start() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    let taken = node.home.path().join("cloneyard/holders/CT-0001.sock");
    fs::create_dir_all(&taken).unwrap();

    let output = run_interactive(&node, None);

    assert_eq!(
        stderr_of_failure(&output),
        format!(
            "error: clone CT-0001 did not start: cannot start the holder: cannot remove {}: \
             Is a directory (os error 21)\n",
            taken.display()
        )
    );
    assert_eq!(clones(&node), format!("{}\n", interactive("error")));
}

#[test]
fn with_a_user_manager_the_holder_runs_in_a_systemd_scope_of_its_own_until_the_clone_stops() {
    let node = Node::new();
    let Some(bus) = env::var_os("DBUS_SESSION_BUS_ADDRESS") else {
        eprintln!("skipped: no DBUS_SESSION_BUS_ADDRESS");
        return;
    };
    let scopes = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .env_clear()
        .env("XDG_RUNTIME_DIR", node.home.path())
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .output();
    if !scopes.as_ref().is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: systemd-run --user --scope fails: {scopes:?}");
        return;
    }
    fake_claude(&node, LOG_IN);
    let repo = repo_with_commit(&node.home.path().join("app"));
    let mut daemon = node.cy("daemon");
    daemon
        .env("PATH", bin_path(&node))
        .env("CY", env!("CARGO_BIN_EXE_cy"))
        .env("DBUS_SESSION_BUS_ADDRESS", &bus);
    let daemon = node.spawn(daemon);
    stdout_of_success(&project_add(&node, &repo));
    stdout_of_success(&account_add(&node, "personal").output().unwrap());
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let holder = recorded(&node, &session, "holder");

    let cgroup = fs::read_to_string(format!("/proc/{}/cgroup", holder.trim())).unwrap();

    let ours = fs::read_to_string(format!("/proc/{}/cgroup", daemon.0.id())).unwrap();
    let unit = cgroup.trim_end().rsplit('/').next().unwrap().to_owned();
    let (name, kind) = unit.rsplit_once('.').unwrap();
    assert!(
        name.starts_with("cloneyard-ct-0001-") && kind == "scope",
        "{cgroup}"
    );
    assert_ne!(cgroup, ours);
    stdout_of_success(&node.cy("clone").args(["stop", "CT-0001"]).output().unwrap());
    wait_until(&format!("{unit} to go"), || {
        !Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", &unit])
            .status()
            .unwrap()
            .success()
    });
}

#[test]
fn clone_run_without_a_prompt_needs_interactive() {
    let (node, _repo, _daemon) = node_with_project_and_account();

    let output = node
        .cy("clone")
        .args(["run", "--project", "app", "--account", "personal"])
        .output()
        .unwrap();

    assert_eq!(
        stderr_of_failure(&output),
        "error: a headless clone needs a prompt\n"
    );
    assert_eq!(clones(&node), "");
}

#[test]
fn clone_send_pastes_a_message_into_an_interactive_clone_and_presses_enter() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");

    let sent = stdout_of_success(&send(&node, "CT-0001", "Say pong"));

    assert_eq!(sent, "working CT-0001\n");
    wait_until("the answer", || {
        events(&node, "CT-0001").ends_with(&["Stop".to_owned()])
    });
    wait_for_state(&node, &interactive("idle"));
    assert_eq!(
        recorded(&node, &session, "lines"),
        "\x1b[200~Say pong\x1b[201~\n"
    );
    assert_eq!(recorded(&node, &session, "pids").lines().count(), 1);
}

#[test]
fn clone_send_refuses_an_interactive_clone_in_a_turn() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    fs::write(node.home.path().join("hold"), "").unwrap();
    stdout_of_success(&run_interactive(&node, Some("Work")));

    let refused = stderr_of_failure(&send(&node, "CT-0001", "And more"));

    assert_eq!(
        refused,
        "error: clone CT-0001 is working, so it takes a message only once its turn has ended\n"
    );
}

#[test]
fn clone_send_to_an_interactive_clone_whose_claude_ended_between_its_turns_resumes_its_session_with_the_message()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let first = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");
    end_claude(&first, &holder);

    let sent = stdout_of_success(&send(&node, "CT-0001", "Again"));

    assert_eq!(sent, "working CT-0001\n");
    wait_until("the second claude", || {
        recorded(&node, &session, "pids").lines().count() == 2
    });
    wait_until("the answer", || {
        recorded(&node, &session, "messages") == "Again\n"
    });
    wait_for_state(&node, &interactive("idle"));
    assert_eq!(
        recorded(&node, &session, "args"),
        format!(
            "--resume\n{session}\n--no-chrome\n--settings\n{}\n--append-system-prompt-file\n{}\n--\nAgain\n",
            settings(&node),
            briefing_of(&node, "CT-0001").display()
        )
    );
}

#[test]
fn a_clone_whose_claude_starts_again_gets_the_attribution_as_it_is_then() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let before = attribution(&node, &session);
    let first = recorded(&node, &session, "pids");
    end_claude(&first, &recorded(&node, &session, "holder"));

    set_attribution(&node, &["off"]);
    stdout_of_success(&send(&node, "CT-0001", "Again"));
    wait_until("the answer", || {
        recorded(&node, &session, "messages") == "Again\n"
    });

    assert_eq!(before, None);
    assert_eq!(
        attribution(&node, &session),
        Some(serde_json::json!({"commit": "", "pr": "", "sessionUrl": false}))
    );
}

/// Kills `claude` and waits until its holder has ended with it.
fn end_claude(claude: &str, holder: &str) {
    let killed = Command::new("kill")
        .args(["-KILL", claude.trim()])
        .status()
        .unwrap();
    assert!(killed.success());
    wait_for_gone(holder);
}

#[test]
fn exit_in_an_interactive_clone_leaves_it_done() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let holder = recorded(&node, &session, "holder");

    stdout_of_success(&send(&node, "CT-0001", "/exit"));

    wait_for_state(&node, &interactive("done"));
    wait_for_gone(&holder);
    assert_eq!(
        stderr_of_failure(&send(&node, "CT-0001", "Hi")),
        "error: clone CT-0001 is done, so it takes no more messages\n"
    );
}

/// `cy attach` on a PTY of its own, with all it printed so far.
struct Terminal {
    pty: Arc<pty_process::blocking::Pty>,
    /// Kept open until `ended`, so the settings of the terminal outlive `cy attach`.
    pts: Option<pty_process::blocking::Pts>,
    child: Child,
    printed: Arc<Mutex<Vec<u8>>>,
    /// Reads until `cy attach` and `pts` have closed the terminal.
    reader: JoinHandle<()>,
}

impl Terminal {
    fn attach(node: &Node, handle: &str, cols: u16, rows: u16) -> Self {
        let (pty, pts) = pty_process::blocking::open().unwrap();
        pty.resize(pty_process::Size::new(rows, cols)).unwrap();
        let mut cy = node.cy("attach");
        cy.arg(handle);
        let child = pty_process::blocking::Command::from(cy)
            .spawn_borrowed(&pts)
            .unwrap();
        let pty = Arc::new(pty);
        let printed = Arc::new(Mutex::new(Vec::new()));
        let reader = thread::spawn({
            let pty = Arc::clone(&pty);
            let printed = Arc::clone(&printed);
            move || {
                let mut buffer = [0; 4096];
                while let Ok(read @ 1..) = (&*pty).read(&mut buffer) {
                    printed.lock().unwrap().extend_from_slice(&buffer[..read]);
                }
            }
        });
        Self {
            pty,
            pts: Some(pts),
            child,
            printed,
            reader,
        }
    }

    fn printed(&self) -> String {
        String::from_utf8_lossy(&self.printed.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, text: &str) {
        wait_until(&format!("{text:?} in {:?}", self.printed()), || {
            self.printed().contains(text)
        });
    }

    fn type_keys(&self, keys: &[u8]) {
        (&*self.pty).write_all(keys).unwrap();
    }

    fn resize(&self, cols: u16, rows: u16) {
        self.pty.resize(pty_process::Size::new(rows, cols)).unwrap();
    }

    /// How `cy attach` exited, all it printed, and whether the terminal is back in its cooked mode with echo.
    fn ended(mut self) -> (ExitStatus, String, bool) {
        let mut status = None;
        wait_until("cy attach to exit", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        let pts = self.pts.take().unwrap();
        let modes = rustix::termios::tcgetattr(&pts).unwrap().local_modes;
        drop(pts);
        wait_until("the end of what cy attach printed", || {
            self.reader.is_finished()
        });
        let cooked = modes.contains(LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG);
        (status.unwrap(), self.printed(), cooked)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cy_attach_shows_the_clone_takes_keys_and_detaches_on_ctrl_close_bracket_with_the_terminal_restored()
 {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let holder = recorded(&node, &session, "holder");

    let terminal = Terminal::attach(&node, "ct-1", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    terminal.wait_for("24 80");
    terminal.type_keys(b"hello\r");
    terminal.wait_for("answered hello");
    terminal.type_keys(b"\x1d");
    let (status, printed, cooked) = terminal.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(printed.starts_with("\x1b[H\x1b[2J"), "{printed:?}");
    assert!(
        printed.ends_with("\x1b[?2004l\x1b[0m\x1b[?25h\r\ndetached from CT-0001\r\n"),
        "{printed:?}"
    );
    assert!(cooked);
    assert_eq!(recorded(&node, &session, "messages"), "hello\n");
    wait_for_state(&node, &interactive("idle"));
    assert!(Path::new("/proc").join(holder.trim()).exists());
}

#[test]
fn a_second_cy_attach_of_another_size_gets_the_modes_and_the_whole_screen_and_follows_its_size() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, Some("Say pong")));
    wait_until("the answer", || {
        events(&node, "CT-0001").ends_with(&["Stop".to_owned()])
    });
    let session = field(&show(&node, "CT-0001"), "session");
    let first = Terminal::attach(&node, "CT-0001", 80, 24);
    first.wait_for("24 80");
    first.type_keys(b"\x1d");
    first.ended();

    let second = Terminal::attach(&node, "CT-0001", 100, 30);
    second.wait_for("30 100");
    second.resize(110, 35);
    second.wait_for("35 110");
    second.type_keys(b"\x1d");
    let (status, printed, _) = second.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(
        printed.starts_with("\x1b[H\x1b[2J\x1b[?2004h\x1b[?25l"),
        "{printed:?}"
    );
    let screen = printed.rsplit("\x1b[H\x1b[2J").next().unwrap();
    assert!(
        screen.contains(&format!("fake claude {session}")) && screen.contains("answered Say pong"),
        "{screen:?}"
    );
}

#[test]
fn cy_attach_starts_a_clone_without_a_process_on_its_session_and_says_when_it_ends() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let first = recorded(&node, &session, "pids");
    let holder = recorded(&node, &session, "holder");
    end_claude(&first, &holder);
    wait_for_state(&node, &interactive("idle"));

    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    terminal.type_keys(b"/exit\r");
    let (status, printed, cooked) = terminal.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(printed.ends_with("clone CT-0001 ended\r\n"), "{printed:?}");
    assert!(!printed.contains("the daemon is gone"), "{printed:?}");
    assert!(cooked);
    assert_eq!(
        recorded(&node, &session, "args"),
        format!(
            "--resume\n{session}\n--no-chrome\n--settings\n{}\n--append-system-prompt-file\n{}\n",
            settings(&node),
            briefing_of(&node, "CT-0001").display()
        )
    );
    wait_for_state(&node, &interactive("done"));
}

/// What the daemon's absence makes `cy attach` print.
const WAITING: &str = "the daemon is gone; waiting for it, Ctrl+] detaches";

#[test]
fn cy_attach_waits_for_a_daemon_that_restarts_and_gets_back_to_the_same_claude() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));

    assert!(daemon.terminate().success());
    terminal.wait_for(WAITING);
    let _daemon = start_daemon(&node);
    wait_until("the screen after the wait", || {
        terminal
            .printed()
            .rsplit(WAITING)
            .next()
            .is_some_and(|after| after.contains(&format!("fake claude {session}")))
    });
    terminal.type_keys(b"hello\r");
    terminal.wait_for("answered hello");
    terminal.type_keys(b"\x1d");
    let (status, printed, cooked) = terminal.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    let after = printed.rsplit(WAITING).next().unwrap();
    assert!(after.starts_with("\r\n\x1b[H\x1b[2J"), "{after:?}");
    assert!(
        printed.ends_with("detached from CT-0001\r\n"),
        "{printed:?}"
    );
    assert!(cooked);
    assert_eq!(recorded(&node, &session, "messages"), "hello\n");
    assert_eq!(recorded(&node, &session, "pids").lines().count(), 1);
}

#[test]
fn ctrl_close_bracket_detaches_cy_attach_while_it_waits_for_the_daemon() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    kill(daemon);
    terminal.wait_for(WAITING);

    terminal.type_keys(b"lost\x1d");
    let (status, printed, cooked) = terminal.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(
        printed.ends_with(&format!(
            "{WAITING}\r\n\x1b[?2004l\x1b[0m\x1b[?25h\r\ndetached from CT-0001\r\n"
        )),
        "{printed:?}"
    );
    assert!(cooked);
}

#[test]
fn ctrl_close_bracket_detaches_cy_attach_at_once_while_a_daemon_that_never_answers_holds_its_attempt()
 {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    kill(daemon);
    terminal.wait_for(WAITING);
    fs::remove_file(node.socket()).unwrap();
    let silent = UnixListener::bind(node.socket()).unwrap();
    let accepted = Arc::new(Mutex::new(Vec::new()));
    thread::spawn({
        let accepted = Arc::clone(&accepted);
        move || {
            for stream in silent.incoming() {
                accepted.lock().unwrap().push(stream);
            }
        }
    });
    wait_until("an attempt to attach", || {
        accepted.lock().unwrap().len() >= 2
    });

    let typed = Instant::now();
    terminal.type_keys(b"\x1d");
    let (status, printed, cooked) = terminal.ended();

    assert!(
        typed.elapsed() < Duration::from_secs(1),
        "{:?}",
        typed.elapsed()
    );
    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(
        printed.ends_with("detached from CT-0001\r\n"),
        "{printed:?}"
    );
    assert!(cooked);
}

#[test]
fn cy_attach_that_waits_for_the_daemon_says_when_the_clone_ended_meanwhile() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    wait_for_state(&node, &interactive("idle"));
    let session = field(&show(&node, "CT-0001"), "session");
    let holder = recorded(&node, &session, "holder");
    let terminal = Terminal::attach(&node, "CT-0001", 80, 24);
    terminal.wait_for(&format!("fake claude {session}"));
    kill(daemon);
    terminal.wait_for(WAITING);

    paste_into_holder(&node, "CT-0001", "/exit");
    wait_for_gone(&holder);
    let _daemon = start_daemon(&node);
    let (status, printed, cooked) = terminal.ended();

    assert!(status.success(), "{status:?}: {printed:?}");
    assert!(printed.ends_with("clone CT-0001 ended\r\n"), "{printed:?}");
    assert!(cooked);
}

#[test]
fn cy_attach_refuses_a_headless_or_a_stopped_clone_and_a_stdin_that_is_no_terminal() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(&node, &format!("{RECORD}\n{ANSWER}"));
    stdout_of_success(&run(&node, "Say pong"));
    fake_interactive(&node);
    stdout_of_success(&run_interactive(&node, None));
    stdout_of_success(&node.cy("clone").args(["stop", "CT-0002"]).output().unwrap());

    let ended: Vec<(Option<i32>, String, bool)> = ["CT-0001", "CT-0002"]
        .map(|handle| {
            let (status, printed, cooked) = Terminal::attach(&node, handle, 80, 24).ended();
            (status.code(), printed, cooked)
        })
        .into();
    let without = node.cy("attach").arg("CT-0002").output().unwrap();

    let restored = "\x1b[H\x1b[2J\x1b[0m\x1b[?25h\r\n";
    assert_eq!(
        ended,
        [
            (
                Some(1),
                format!("{restored}error: clone CT-0001 is headless, so it has no terminal\r\n"),
                true
            ),
            (
                Some(1),
                format!("{restored}error: clone CT-0002 is stopped, so it runs no more\r\n"),
                true
            ),
        ]
    );
    assert_eq!(
        stderr_of_failure(&without),
        "error: cy attach needs a terminal on stdin\n"
    );
}

/// Runs each line of `$HOME/commands` in the clone and records what they print and their exit codes as `commands`; after [`RECORD`].
const RUN_COMMANDS: &str = r#"while IFS= read -r command; do
    sh -c "$command" 2>&1
    echo "exit $?"
done < "$HOME/commands" > "$out/commands""#;

/// The output of `commands`, run by a new clone with `handle` in its sandbox, and that clone's session.
fn in_a_clone(node: &Node, handle: &str, commands: &[&str]) -> (String, String) {
    fs::write(
        node.home.path().join("commands"),
        commands.join("\n") + "\n",
    )
    .unwrap();
    fake_headless(
        node,
        &format!("{BRIEFING}\n{HOOK}\n{RECORD}\n{RUN_COMMANDS}\n{ANSWER}"),
    );
    assert_eq!(
        stdout_of_success(&run(node, "Decide")),
        format!("{handle}\n")
    );
    wait_until("the turn to end", || {
        field(&show(node, handle), "state") == "idle"
    });
    let session = field(&show(node, handle), "session");
    (recorded(node, &session, "commands"), session)
}

fn decision(node: &Node, args: &[&str]) -> String {
    stdout_of_success(&node.cy("decision").args(args).output().unwrap())
}

/// The lines of `cy decisions --all` without their day.
fn all_decisions(node: &Node) -> Vec<String> {
    let output = node.cy("decisions").arg("--all").output().unwrap();
    stdout_of_success(&output)
        .lines()
        .filter(|line| line.starts_with("D-"))
        .map(|line| {
            let mut cells = line.splitn(3, "  ");
            let (number, _day) = (cells.next().unwrap(), cells.next().unwrap());
            format!("{number}  {}", cells.next().unwrap())
        })
        .collect()
}

#[test]
fn a_clone_proposes_decisions_with_cy_from_its_path_and_only_its_user_accepts_them() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    decision(&node, &["add", "Lists page by cursor."]);

    let (printed, _) = in_a_clone(
        &node,
        "CT-0001",
        &[
            "cy decision add --repo app 'Dates are UTC.'",
            "cy decision supersede D-1 'Lists page by offset.'",
            "cy decision accept D-2",
            "cy decision reject D-1",
            "cy decisions review --yes",
            "cy decision add --project app 'Tabs.'",
            "cy decision add ' '",
        ],
    );
    wait_until("the proposals", || all_decisions(&node).len() == 3);
    let proposed = all_decisions(&node);
    let accepted = decision(&node, &["accept", "D-3"]);

    assert_eq!(
        printed,
        "proposed the decision; it holds once your user accepts it\n\
         exit 0\n\
         proposed the decision; it holds once your user accepts it\n\
         exit 0\n\
         error: a clone can't accept or reject a decision, only its user can\n\
         exit 1\n\
         error: a clone can't accept or reject a decision, only its user can\n\
         exit 1\n\
         error: a clone can't accept or reject a decision, only its user can\n\
         exit 1\n\
         error: a clone proposes decisions only for its own project, so leave out --project\n\
         exit 1\n\
         error: a decision needs a text\n\
         exit 1\n"
    );
    assert_eq!(
        proposed,
        [
            "D-1  you      accepted                          Lists page by cursor.",
            "D-2  CT-0001  proposed                repo app  Dates are UTC.",
            "D-3  CT-0001  proposed  replaces D-1            Lists page by offset.",
        ]
    );
    assert_eq!(accepted, "accepted D-3\n");
    assert_eq!(
        all_decisions(&node)[0],
        "D-1  you      superseded  replaced by D-3            Lists page by cursor."
    );
}

#[test]
fn cy_in_a_clone_whose_spool_is_gone_fails_to_propose_a_decision() {
    let node = Node::new();
    let spool = node.home.path().join("spool");

    let output = node
        .cy("decision")
        .args(["add", "Dates are UTC."])
        .env("CLONEYARD_SPOOL", &spool)
        .output()
        .unwrap();

    let error = stderr_of_failure(&output);
    assert!(error.contains("cannot open"), "{error}");
}

/// The decisions that the clone with `handle` started with, as `D-1: <text>`.
fn started_with(node: &Node, handle: &str) -> Vec<String> {
    fs::read_to_string(briefing_of(node, handle))
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .filter(|line| line.starts_with("D-"))
        .map(str::to_owned)
        .collect()
}

/// The numbers and texts in the file with the decisions of the node's project.
fn in_the_file(node: &Node) -> Vec<String> {
    fs::read_to_string(decisions_file(node))
        .unwrap()
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            format!(
                "{}: {}",
                line["id"].as_str().unwrap(),
                line["decision"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn a_clone_starts_with_the_decisions_that_hold_and_not_with_one_replaced_or_proposed() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    decision(&node, &["add", "Lists page by cursor."]);
    let start = |handle: &str, commands: &[&str]| {
        in_a_clone(&node, handle, commands);
        let started = started_with(&node, handle);
        assert_eq!(in_the_file(&node), started);
        started
    };

    let after_add = start("CT-0001", &["true"]);
    decision(&node, &["supersede", "D-1", "Lists page by offset."]);
    let after_supersede = start("CT-0002", &["cy decision add 'Dates are UTC.'"]);
    wait_until("the proposal", || all_decisions(&node).len() == 3);
    let while_proposed = start("CT-0003", &["true"]);
    decision(&node, &["accept", "D-3"]);
    let after_accept = start("CT-0004", &["true"]);

    assert_eq!(after_add, ["D-1: Lists page by cursor."]);
    assert_eq!(after_supersede, ["D-2: Lists page by offset."]);
    assert_eq!(while_proposed, after_supersede);
    assert_eq!(
        after_accept,
        ["D-2: Lists page by offset.", "D-3: Dates are UTC."]
    );
}

#[test]
fn a_running_clone_reads_the_decisions_that_a_later_clone_started_with_but_cannot_write_them() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_headless(
        &node,
        &format!(
            "{RECORD}\n{WAIT_FOR_GO}\n\
             file=$(printf '%s' \"$*\" | sed -n 's|.*Read(/\\([^)]*decisions.jsonl\\)).*|\\1|p')\n\
             cat \"$file\" > \"$out/decisions\" 2>&1\n\
             {{ echo planted >> \"$file\"; }} 2> \"$out/decisions-write-error\"\n\
             {ANSWER}"
        ),
    );
    stdout_of_success(&run(&node, "First"));
    let session = field(&show(&node, "CT-0001"), "session");
    recorded(&node, &session, "prompt");
    decision(&node, &["add", "Dates are UTC."]);
    stdout_of_success(&run(&node, "Second"));

    let file = decisions_file(&node);
    fs::write(node.home.path().join("go"), "").unwrap();

    let write_error = recorded(&node, &session, "decisions-write-error");
    assert_eq!(
        recorded(&node, &session, "decisions"),
        fs::read_to_string(&file).unwrap()
    );
    assert_eq!(in_the_file(&node), ["D-1: Dates are UTC."]);
    assert!(write_error.contains("Permission denied"), "{write_error}");
}

/// Has the turns that look for decisions from now on answer with `decisions`.
fn find_decisions(node: &Node, decisions: &serde_json::Value) {
    let result = serde_json::json!({
        "type": "result",
        "is_error": false,
        "structured_output": {"decisions": decisions},
        "modelUsage": {"claude-haiku-5-5": {
            "inputTokens": 27_113,
            "outputTokens": 1_132,
            "cacheCreationInputTokens": 27_518,
            "costUSD": 0.008_780_9,
        }},
    });
    fs::write(node.home.path().join("search"), result.to_string()).unwrap();
}

const BY_OFFSET: &str = "Pagination by offset, like everywhere else";

#[test]
fn what_the_user_settled_in_a_stopped_clone_is_proposed_when_they_said_it() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_is_told(&node, BY_OFFSET, "");
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([
            {
                "said": "pagination by offset … everywhere else",
                "settled": "here",
                "decision": "Lists page by offset\u{1b}[31m, not by cursor.",
            },
            {"said": "skip the tests", "settled": "here", "decision": "Commits skip the tests."},
            {"said": BY_OFFSET, "settled": "before", "decision": "Pages have numbers."},
        ]),
    );
    stdout_of_success(&run(&node, "Add a list"));

    stop_when_idle(&node, "CT-0001");
    wait_until("the search", || !all_decisions(&node).is_empty());

    assert_eq!(
        all_decisions(&node),
        ["D-1  CT-0001  proposed  Lists page by offset [31m, not by cursor."]
    );
    let turn = |name| recorded(&node, "search", name);
    assert_eq!(
        turn("input"),
        format!(
            "<session>\nUser: {BY_OFFSET}\nAssistant: pong\n</session>\n\n\
             Pick out the decisions of this session's user."
        )
    );
    assert_eq!(turn("cwd"), recorded(&node, "handoff", "cwd"));
    let denied = turn("read-error");
    assert!(denied.contains("Permission denied"), "{denied}");
}

#[test]
fn a_decision_that_the_clone_proposed_itself_is_known_to_the_search_and_not_proposed_again() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_is_told(
        &node,
        BY_OFFSET,
        "cy decision add 'Lists page by offset.' > /dev/null",
    );
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([{
            "said": BY_OFFSET,
            "settled": "here",
            "decision": "Lists page by offset, not by cursor.",
            "compared": "known",
            "of": "D-1",
        }]),
    );
    stdout_of_success(&run(&node, "Add a list"));

    stop_when_idle(&node, "CT-0001");
    let input = recorded(&node, "search", "input");
    let used = "app      decisions  27.1k  1.1k  27.5k  $0.0088";
    wait_until("the end of the search", || {
        let usage = node.cy("usage").output().unwrap();
        stdout_of_success(&usage).lines().any(|line| line == used)
    });

    assert!(
        input.contains("\n<decisions>\nD-1 (proposed): Lists page by offset.\n</decisions>\n"),
        "{input}"
    );
    assert_eq!(
        all_decisions(&node),
        ["D-1  CT-0001  proposed  Lists page by offset."]
    );
}

#[test]
fn a_search_that_the_daemons_stop_cuts_is_run_again_after_the_next_start() {
    let (node, _repo, daemon) = node_with_project_and_account();
    fake_that_is_told(&node, BY_OFFSET, "");
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([
            {"said": BY_OFFSET, "settled": "here", "decision": "Lists page by offset."},
        ]),
    );
    let hold = node.home.path().join("hold-search");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run(&node, "Add a list"));
    stop_when_idle(&node, "CT-0001");
    let cut = recorded(&node, "search", "pid");

    daemon.terminate();

    wait_for_gone(&cut);
    fs::remove_file(hold).unwrap();
    let _daemon = start_daemon(&node);
    wait_until("the search", || !all_decisions(&node).is_empty());
    assert_eq!(
        all_decisions(&node),
        ["D-1  CT-0001  proposed  Lists page by offset."]
    );
}

/// What `cy decisions review` prints without a terminal, the days of the proposals left out.
fn review(node: &Node, args: &[&str]) -> String {
    let mut review = node.cy("decisions");
    review.arg("review").args(args).stdin(Stdio::null());
    let printed = stdout_of_success(&review.output().unwrap());
    printed
        .lines()
        .map(|line| {
            let cells: Vec<&str> = line.split("  ").collect();
            match cells[..] {
                [number, _day, clone] if number.starts_with("D-") => {
                    format!("{number}  {clone}\n")
                }
                _ => format!("{line}\n"),
            }
        })
        .collect()
}

#[test]
fn a_review_with_yes_accepts_what_was_found_for_the_next_clone_and_one_without_a_terminal_lists_it()
{
    let (node, _repo, _daemon) = node_with_project_and_account();
    decision(&node, &["add", "Lists page by cursor."]);
    fake_that_is_told(&node, BY_OFFSET, "");
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([{
            "said": BY_OFFSET,
            "settled": "here",
            "decision": "Lists page by offset.",
            "compared": "changed",
            "of": "D-1",
        }]),
    );
    stdout_of_success(&run(&node, "Add a list"));
    stop_when_idle(&node, "CT-0001");
    wait_until("the search", || all_decisions(&node).len() == 2);

    let listed = node.cy("decisions").output().unwrap();
    let without_a_terminal = review(&node, &[]);
    let with_yes = review(&node, &["--yes"]);
    let after = review(&node, &["--project", "app"]);
    stdout_of_success(&run(&node, "Add another list"));

    assert!(
        stdout_of_success(&listed).ends_with("\n1 proposed: cy decisions review --project app\n")
    );
    let proposal = format!(
        "D-2  CT-0001\n\
         \x20 Lists page by offset.\n\
         \x20 you said   {BY_OFFSET}\n\
         \x20 replaces   D-1  Lists page by cursor.\n"
    );
    assert_eq!(
        without_a_terminal,
        format!("1 proposed, which only a terminal or --yes settles:\n{proposal}")
    );
    assert_eq!(
        with_yes,
        format!("{proposal}accepted 1, rejected 0, skipped 0\n")
    );
    assert_eq!(after, "no proposed decisions\n");
    assert_eq!(
        started_with(&node, "CT-0002"),
        ["D-2: Lists page by offset."]
    );
}

#[test]
fn a_search_waits_for_the_turn_of_another_clone_of_the_account_and_the_review_names_it() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_is_told(
        &node,
        BY_OFFSET,
        "while [ -e \"$HOME/hold\" ]; do sleep 0.02; done",
    );
    hand_off(&node, "Added the list.", "Test it.");
    find_decisions(
        &node,
        &serde_json::json!([
            {"said": BY_OFFSET, "settled": "here", "decision": "Lists page by offset."},
        ]),
    );
    stdout_of_success(&run(&node, "Add a list"));
    wait_until("the turn to end", || {
        field(&show(&node, "CT-0001"), "state") == "idle"
    });
    let hold = node.home.path().join("hold");
    fs::write(&hold, "").unwrap();
    stdout_of_success(&run(&node, "Add another list"));
    stop_when_idle(&node, "CT-0001");
    handoff_of(&node, "CT-0001");

    let while_it_works = review(&node, &[]);
    fs::remove_file(hold).unwrap();
    wait_until("the turn to end", || {
        field(&show(&node, "CT-0002"), "state") == "idle"
    });
    review(&node, &[]);
    wait_until("the search", || !all_decisions(&node).is_empty());

    assert_eq!(
        while_it_works,
        "no proposed decisions\nCT-0001 is still to be looked through\n"
    );
    assert_eq!(
        all_decisions(&node),
        ["D-1  CT-0001  proposed  Lists page by offset."]
    );
}

#[test]
fn a_review_names_a_failed_search_and_tries_it_again_and_usage_counts_both_turns() {
    let (node, _repo, _daemon) = node_with_project_and_account();
    fake_that_is_told(&node, BY_OFFSET, "");
    hand_off(&node, "Added the list.", "Test it.");
    let refused = serde_json::json!({
        "type": "result",
        "is_error": true,
        "terminal_reason": "api_error",
        "result": "API Error: Overloaded",
        "modelUsage": {"claude-haiku-5-5": {
            "inputTokens": 1_000,
            "outputTokens": 100,
            "costUSD": 0.001,
        }},
    });
    fs::write(node.home.path().join("search"), refused.to_string()).unwrap();
    stdout_of_success(&run(&node, "Add a list"));
    stop_when_idle(&node, "CT-0001");
    let used = |by: &str| {
        let usage = stdout_of_success(&node.cy("usage").output().unwrap());
        let row = usage.lines().find(|line| line.contains(by));
        row.unwrap_or_default().to_owned()
    };
    wait_until("the search to fail", || !used("decisions").is_empty());
    let failed = used("decisions");
    find_decisions(
        &node,
        &serde_json::json!([
            {"said": BY_OFFSET, "settled": "here", "decision": "Lists page by offset."},
        ]),
    );

    let tried_again = review(&node, &[]);
    wait_until("the search", || !all_decisions(&node).is_empty());

    assert_eq!(
        tried_again,
        "no proposed decisions\n\
         CT-0001 is still to be looked through, after it failed: api_error: API Error: Overloaded\n"
    );
    assert_eq!(failed, "app      decisions   1.0k  100      0  $0.0010");
    assert_eq!(
        used("decisions"),
        "app      decisions  28.1k  1.2k  27.5k  $0.0098"
    );
}
