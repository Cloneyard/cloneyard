use cloneyard_api::MethodError;
use cloneyard_api::clone::{
    AttachError, Clone, EventsError, EventsResult, Handle, HandleParams, HandoffError,
    HandoffResult, HookEvent, Mode, RemoveError, RemoveParams, ResizeError, RunError, RunParams,
    SendError, Session, State, StopError, Usage,
};
use cloneyard_api::handoff::{self, Handoff, Item};
use regex::Regex;
use serde_json::{Value, json};
use ulid::Ulid;

fn handle_pattern() -> Regex {
    let schema = schemars::schema_for!(Handle);
    Regex::new(schema.as_value()["pattern"].as_str().unwrap()).unwrap()
}

#[test]
fn a_handle_prints_as_ct_and_at_least_four_digits() {
    let printed: Vec<String> = [1, 42, 9999, 12345]
        .map(|number| Handle::new(number).to_string())
        .into();

    assert_eq!(printed, ["CT-0001", "CT-0042", "CT-9999", "CT-12345"]);
    for text in &printed {
        assert!(handle_pattern().is_match(text), "{text}");
    }
}

#[test]
fn a_handle_reads_as_people_type_it() {
    for text in ["CT-0042", "ct-42", "Ct-042", "CT-42"] {
        assert_eq!(text.parse::<Handle>(), Ok(Handle::new(42)), "{text}");
    }
}

#[test]
fn a_handle_refuses_what_is_not_ct_and_a_number() {
    for text in [
        "",
        "CT-",
        "CT42",
        "XY-0042",
        "CT-42a",
        "CT--42",
        "CT-+42",
        "CT-99999999999",
    ] {
        let error = text.parse::<Handle>().unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("invalid handle {text:?}: a handle is CT- and a number, such as CT-0042")
        );
    }
}

#[test]
fn a_malformed_handle_in_params_fails_to_deserialize() {
    let parsed: Result<HandleParams, _> = serde_json::from_value(json!({"handle": "CT-x"}));

    assert!(parsed.is_err());
}

#[test]
fn each_error_of_clone_run_has_its_own_code_and_its_fields_as_data() {
    let encoded: Vec<(i64, Value)> = [
        RunError::UnknownProject {
            name: "app".to_owned(),
        }
        .encode(),
        RunError::UnknownAccount {
            name: "personal".to_owned(),
        }
        .encode(),
        RunError::NoSandbox {
            config: "/home/me/.config/cloneyard/node.toml".to_owned(),
        }
        .encode(),
        RunError::NoPrompt {
            mode: Mode::Headless,
        }
        .encode(),
        RunError::NoRepo {
            project: "crm".to_owned(),
        }
        .encode(),
        RunError::UnknownRepo {
            project: "crm".to_owned(),
            name: "web".to_owned(),
        }
        .encode(),
        RunError::SeveralRepos {
            project: "crm".to_owned(),
            repos: vec!["crm-backend".to_owned(), "crm-frontend".to_owned()],
        }
        .encode(),
        RunError::NoAccount {
            project: "app".to_owned(),
        }
        .encode(),
        RunError::AccountNotAllowed {
            project: "app".to_owned(),
            account: "work".to_owned(),
            allowed: vec!["personal".to_owned(), "ci".to_owned()],
        }
        .encode(),
        RunError::NoBranch {
            repo: "web".to_owned(),
            branch: "origin/main".to_owned(),
        }
        .encode(),
    ]
    .into_iter()
    .map(|encoded| {
        let (code, data) = encoded.unwrap();
        (code.code, data)
    })
    .collect();

    assert_eq!(
        encoded,
        [
            (1200, json!({"name": "app"})),
            (1201, json!({"name": "personal"})),
            (
                1204,
                json!({"config": "/home/me/.config/cloneyard/node.toml"})
            ),
            (1207, json!({"mode": "headless"})),
            (1210, json!({"project": "crm"})),
            (1211, json!({"project": "crm", "name": "web"})),
            (
                1212,
                json!({"project": "crm", "repos": ["crm-backend", "crm-frontend"]})
            ),
            (1213, json!({"project": "app"})),
            (
                1214,
                json!({"project": "app", "account": "work", "allowed": ["personal", "ci"]})
            ),
            (1215, json!({"repo": "web", "branch": "origin/main"})),
        ]
    );
}

#[test]
fn each_error_of_the_other_clone_methods_has_its_own_code_and_its_fields_as_data() {
    let handle = Handle::new(1);
    let encoded: Vec<(i64, Value)> = [
        StopError::UnknownClone { handle }.encode(),
        StopError::NotRunning {
            handle,
            state: State::Done,
        }
        .encode(),
        EventsError::UnknownClone { handle }.encode(),
        HandoffError::UnknownClone { handle }.encode(),
        SendError::UnknownClone { handle }.encode(),
        SendError::Busy {
            handle,
            state: State::Working,
        }
        .encode(),
        SendError::Ended {
            handle,
            state: State::Stopped,
        }
        .encode(),
        AttachError::NotInteractive { handle }.encode(),
        AttachError::Ended {
            handle,
            state: State::Done,
        }
        .encode(),
        ResizeError::NotRunning {
            handle,
            state: State::Idle,
        }
        .encode(),
        AttachError::NotStarted {
            handle,
            reason: "cannot start claude: No such file or directory (os error 2)".to_owned(),
        }
        .encode(),
        RemoveError::UnknownClone { handle }.encode(),
        RemoveError::NotEnded {
            handle,
            state: State::Idle,
        }
        .encode(),
        RemoveError::Unsaved {
            handle,
            commits: 2,
            files: 1,
            names: vec!["notes.md".to_owned()],
        }
        .encode(),
        RemoveError::Unchecked {
            handle,
            reason: "git took more than 60 s".to_owned(),
        }
        .encode(),
    ]
    .into_iter()
    .map(|encoded| {
        let (code, data) = encoded.unwrap();
        (code.code, data)
    })
    .collect();

    assert_eq!(
        encoded,
        [
            (1202, json!({"handle": "CT-0001"})),
            (1203, json!({"handle": "CT-0001", "state": "done"})),
            (1202, json!({"handle": "CT-0001"})),
            (1202, json!({"handle": "CT-0001"})),
            (1202, json!({"handle": "CT-0001"})),
            (1205, json!({"handle": "CT-0001", "state": "working"})),
            (1206, json!({"handle": "CT-0001", "state": "stopped"})),
            (1208, json!({"handle": "CT-0001"})),
            (1206, json!({"handle": "CT-0001", "state": "done"})),
            (1203, json!({"handle": "CT-0001", "state": "idle"})),
            (
                1209,
                json!({
                    "handle": "CT-0001",
                    "reason": "cannot start claude: No such file or directory (os error 2)"
                })
            ),
            (1202, json!({"handle": "CT-0001"})),
            (1219, json!({"handle": "CT-0001", "state": "idle"})),
            (
                1220,
                json!({"handle": "CT-0001", "commits": 2, "files": 1, "names": ["notes.md"]})
            ),
            (
                1221,
                json!({"handle": "CT-0001", "reason": "git took more than 60 s"})
            ),
        ]
    );
}

#[test]
fn a_refused_removal_says_what_would_be_lost_and_how_to_remove_the_clone_anyway() {
    let handle = Handle::new(42);
    let unsaved = |commits, files, names: &[&str]| {
        RemoveError::Unsaved {
            handle,
            commits,
            files,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
        .to_string()
    };

    let messages = [
        RemoveError::NotEnded {
            handle,
            state: State::Idle,
        }
        .to_string(),
        unsaved(2, 3, &["src/a.rs", "src/b.rs", "notes.md"]),
        unsaved(1, 0, &[]),
        unsaved(0, 1, &["notes.md"]),
        unsaved(1, 1, &["notes.md"]),
        unsaved(0, 12, &["a", "b", "c", "d", "e"]),
        RemoveError::Unchecked {
            handle,
            reason: "git says fatal: not a git repository: '.git'".to_owned(),
        }
        .to_string(),
    ];

    assert_eq!(
        messages,
        [
            "clone CT-0042 is idle; end it first with cy clone stop CT-0042",
            "clone CT-0042 has 2 commits and 3 files that are nowhere else \
             (src/a.rs, src/b.rs, notes.md); --force removes them too",
            "clone CT-0042 has 1 commit that is nowhere else; --force removes it too",
            "clone CT-0042 has 1 file that is nowhere else (notes.md); --force removes it too",
            "clone CT-0042 has 1 commit and 1 file that are nowhere else (notes.md); \
             --force removes them too",
            "clone CT-0042 has 12 files that are nowhere else (a, b, c, d, e and 7 more); \
             --force removes them too",
            "cannot tell whether clone CT-0042 has work that is nowhere else: \
             git says fatal: not a git repository: '.git'; --force removes it anyway",
        ]
    );
}

#[test]
fn a_removal_is_not_forced_unless_it_says_so() {
    let params: RemoveParams = serde_json::from_value(json!({"handle": "CT-0001"})).unwrap();

    assert!(!params.force);
}

#[test]
fn the_clone_errors_name_the_project_account_clone_or_settings() {
    let handle = Handle::new(7);
    let messages = [
        RunError::UnknownProject {
            name: "app".to_owned(),
        }
        .to_string(),
        RunError::UnknownAccount {
            name: "personal".to_owned(),
        }
        .to_string(),
        RunError::NoSandbox {
            config: "/home/me/.config/cloneyard/node.toml".to_owned(),
        }
        .to_string(),
        RunError::NoPrompt {
            mode: Mode::Headless,
        }
        .to_string(),
        RunError::NoRepo {
            project: "crm".to_owned(),
        }
        .to_string(),
        RunError::UnknownRepo {
            project: "crm".to_owned(),
            name: "web".to_owned(),
        }
        .to_string(),
        RunError::SeveralRepos {
            project: "crm".to_owned(),
            repos: vec!["crm-backend".to_owned(), "crm-frontend".to_owned()],
        }
        .to_string(),
        StopError::UnknownClone { handle }.to_string(),
        StopError::NotRunning {
            handle,
            state: State::Stopped,
        }
        .to_string(),
        SendError::Busy {
            handle,
            state: State::Blocked,
        }
        .to_string(),
        SendError::Ended {
            handle,
            state: State::Stopped,
        }
        .to_string(),
        AttachError::NotInteractive { handle }.to_string(),
        AttachError::Ended {
            handle,
            state: State::Done,
        }
        .to_string(),
        ResizeError::NotRunning {
            handle,
            state: State::Idle,
        }
        .to_string(),
        AttachError::NotStarted {
            handle,
            reason: "cannot start claude: No such file or directory (os error 2)".to_owned(),
        }
        .to_string(),
    ];

    assert_eq!(
        messages,
        [
            "no project app",
            "no account personal",
            "this kernel has no Landlock, so clones can't run in the sandbox; \
             set unsandboxed = true in /home/me/.config/cloneyard/node.toml to run them without it",
            "a headless clone needs a prompt",
            "project crm has no repo on this node",
            "no repo web in project crm",
            "project crm has several repos, pick one: crm-backend, crm-frontend",
            "no clone CT-0007",
            "clone CT-0007 is stopped, not running",
            "clone CT-0007 is blocked, so it takes a message only once its turn has ended",
            "clone CT-0007 is stopped, so it takes no more messages",
            "clone CT-0007 is headless, so it has no terminal",
            "clone CT-0007 is done, so it runs no more",
            "clone CT-0007 has no terminal while it runs no process",
            "clone CT-0007 did not start again: cannot start claude: \
             No such file or directory (os error 2)",
        ]
    );
}

#[test]
fn the_errors_of_clone_run_from_a_projects_properties_name_the_property() {
    let messages = [
        RunError::NoAccount {
            project: "app".to_owned(),
        }
        .to_string(),
        RunError::AccountNotAllowed {
            project: "app".to_owned(),
            account: "work".to_owned(),
            allowed: vec!["personal".to_owned(), "ci".to_owned()],
        }
        .to_string(),
        RunError::NoBranch {
            repo: "web".to_owned(),
            branch: "origin/main".to_owned(),
        }
        .to_string(),
    ];

    assert_eq!(
        messages,
        [
            "project app has no default account; name one, \
             or set the account property of the project or your profile",
            "project app doesn't allow account work; it allows personal, ci",
            "repo web has no branch origin/main, which its branch property names",
        ]
    );
}

#[test]
fn each_error_of_clone_run_from_a_handoff_has_its_own_code_and_says_why_the_clone_has_none() {
    let handle = Handle::new(1);
    let errors = [
        RunError::UnknownClone { handle },
        RunError::NoHandoff { handle },
        RunError::HandoffFailed {
            handle,
            reason: "Not logged in".to_owned(),
        },
        RunError::OtherProject {
            handle,
            clone_project: "crm".to_owned(),
            project: "app".to_owned(),
        },
    ];

    let encoded = errors.map(|error| {
        let (code, data) = error.encode().unwrap();
        (code.code, error.to_string(), data)
    });

    assert_eq!(
        encoded,
        [
            (1202, "no clone CT-0001", json!({"handle": "CT-0001"})),
            (
                1216,
                "clone CT-0001 has no handoff; it gets one when its session ends or compacts",
                json!({"handle": "CT-0001"})
            ),
            (
                1217,
                "the handoff of clone CT-0001 failed: Not logged in",
                json!({"handle": "CT-0001", "reason": "Not logged in"})
            ),
            (
                1218,
                "clone CT-0001 is in project crm, not app",
                json!({"handle": "CT-0001", "clone_project": "crm", "project": "app"})
            ),
        ]
        .map(|(code, message, data)| (code, message.to_owned(), data))
    );
}

#[test]
fn a_clone_is_in_a_turn_while_working_or_blocked_and_has_ended_once_stopped_or_done() {
    let states = [
        State::Working,
        State::Blocked,
        State::Idle,
        State::Error,
        State::Stopped,
        State::Done,
    ];

    assert_eq!(
        states.map(State::in_turn),
        [true, true, false, false, false, false]
    );
    assert_eq!(
        states.map(State::ended),
        [false, false, false, false, true, true]
    );
}

#[test]
fn a_clone_goes_on_the_wire_with_its_handle_mode_and_state_as_text() {
    let id = Ulid::generate();
    let session = Ulid::generate();
    let usage = Usage {
        input_tokens: 2,
        output_tokens: 10,
        cache_read_tokens: 4848,
        cache_creation_tokens: 29335,
        cost_usd_micros: 6704,
    };
    let clone = Clone {
        id,
        handle: Handle::new(1),
        project: "app".to_owned(),
        repo: "app".to_owned(),
        account: "personal".to_owned(),
        mode: Mode::Headless,
        state: State::Working,
        reason: None,
        branch: "cloneyard/ct-0001".to_owned(),
        checkout: "/data/clones/x/checkout".to_owned(),
        unsandboxed: false,
        from: Some(Handle::new(7)),
        sessions: vec![Session {
            id: session,
            provider_id: "2f6c".to_owned(),
            usage,
        }],
        usage,
    };

    let json = serde_json::to_value(&clone).unwrap();

    let usage_json = json!({
        "input_tokens": 2,
        "output_tokens": 10,
        "cache_read_tokens": 4848,
        "cache_creation_tokens": 29335,
        "cost_usd_micros": 6704,
    });
    assert_eq!(
        json,
        json!({
            "id": id.to_string(),
            "handle": "CT-0001",
            "project": "app",
            "repo": "app",
            "account": "personal",
            "mode": "headless",
            "state": "working",
            "reason": null,
            "branch": "cloneyard/ct-0001",
            "checkout": "/data/clones/x/checkout",
            "unsandboxed": false,
            "from": "CT-0007",
            "sessions": [{"id": session.to_string(), "provider_id": "2f6c", "usage": usage_json}],
            "usage": usage_json,
        })
    );
    assert_eq!(serde_json::from_value::<Clone>(json).unwrap(), clone);
}

#[test]
fn every_state_goes_on_the_wire_as_it_prints() {
    for state in [
        State::Working,
        State::Blocked,
        State::Idle,
        State::Done,
        State::Error,
        State::Stopped,
    ] {
        let json = serde_json::to_value(state).unwrap();

        assert_eq!(json, json!(state.to_string()));
        assert_eq!(serde_json::from_value::<State>(json).unwrap(), state);
    }
}

#[test]
fn run_params_take_a_headless_clone_without_a_mode_and_an_interactive_one_without_a_prompt() {
    let headless: RunParams =
        serde_json::from_value(json!({"project": "app", "account": "personal", "prompt": "Hi"}))
            .unwrap();
    let interactive: RunParams = serde_json::from_value(
        json!({"project": "app", "account": "personal", "mode": "interactive"}),
    )
    .unwrap();

    assert_eq!(
        (headless.mode, headless.prompt.as_deref()),
        (Mode::Headless, Some("Hi"))
    );
    assert_eq!(
        (interactive.mode, interactive.prompt),
        (Mode::Interactive, None)
    );
}

#[test]
fn run_params_take_no_account_for_the_default_one_and_no_clone_for_the_repos_last_handoff() {
    let params: RunParams =
        serde_json::from_value(json!({"project": "app", "prompt": "Hi"})).unwrap();
    let from: RunParams =
        serde_json::from_value(json!({"project": "app", "from": "CT-0001"})).unwrap();

    assert_eq!((params.account, params.from), (None, None));
    assert_eq!(from.from, Some(Handle::new(1)));
}

#[test]
fn every_mode_goes_on_the_wire_as_it_prints() {
    for mode in [Mode::Headless, Mode::Interactive] {
        let json = serde_json::to_value(mode).unwrap();

        assert_eq!(json, json!(mode.to_string()));
        assert_eq!(serde_json::from_value::<Mode>(json).unwrap(), mode);
    }
    assert_eq!(Mode::Interactive.to_string(), "interactive");
}

#[test]
fn hook_events_go_on_the_wire_with_their_time_session_hook_and_tool() {
    let id = Ulid::generate();
    let result = EventsResult {
        events: vec![HookEvent {
            id,
            at: 1_764_000_000_123,
            session: "2f6c".to_owned(),
            hook: "PreToolUse".to_owned(),
            tool: Some("Bash".to_owned()),
        }],
    };

    let json = serde_json::to_value(&result).unwrap();

    assert_eq!(
        json,
        json!({"events": [{
            "id": id.to_string(),
            "at": 1_764_000_000_123_i64,
            "session": "2f6c",
            "hook": "PreToolUse",
            "tool": "Bash",
        }]})
    );
    assert_eq!(
        serde_json::from_value::<EventsResult>(json).unwrap(),
        result
    );
}

#[test]
fn a_handoff_goes_on_the_wire_with_its_state_and_the_clones_that_left_its_open_items() {
    let id = Ulid::generate();
    let result = HandoffResult {
        handoff: Some(Handoff {
            id,
            session: "2f6c".to_owned(),
            at: 1_766_700_000_123,
            compacted: false,
            state: handoff::State::Written,
            reason: None,
            cost_usd_micros: Some(1_412),
            done: vec!["Added the export.".to_owned()],
            in_progress: Vec::new(),
            next_steps: vec![
                Item {
                    text: "Make JSON the default.".to_owned(),
                    from: Some(Handle::new(1)),
                },
                Item {
                    text: "Remove to_csv.".to_owned(),
                    from: None,
                },
            ],
            open_questions: Vec::new(),
        }),
    };

    let json = serde_json::to_value(&result).unwrap();

    assert_eq!(
        json,
        json!({"handoff": {
            "id": id.to_string(),
            "session": "2f6c",
            "at": 1_766_700_000_123_i64,
            "compacted": false,
            "state": "written",
            "reason": null,
            "cost_usd_micros": 1_412,
            "done": ["Added the export."],
            "in_progress": [],
            "next_steps": [
                {"text": "Make JSON the default.", "from": "CT-0001"},
                {"text": "Remove to_csv.", "from": null},
            ],
            "open_questions": [],
        }})
    );
    assert_eq!(
        serde_json::from_value::<HandoffResult>(json).unwrap(),
        result
    );
}

#[test]
fn usages_add_up_field_by_field() {
    let usage = |tokens: u64| Usage {
        input_tokens: tokens,
        output_tokens: tokens * 2,
        cache_read_tokens: tokens * 3,
        cache_creation_tokens: tokens * 4,
        cost_usd_micros: tokens * 5,
    };

    let total: Usage = [usage(1), usage(10)].into_iter().sum();

    assert_eq!(total, usage(11));
    assert_eq!([].into_iter().sum::<Usage>(), Usage::default());
}

#[test]
fn usages_add_up_to_the_largest_number_at_most() {
    let most = Usage {
        input_tokens: u64::MAX,
        output_tokens: u64::MAX,
        cache_read_tokens: u64::MAX,
        cache_creation_tokens: u64::MAX,
        cost_usd_micros: u64::MAX,
    };

    assert_eq!(most + most, most);
}
