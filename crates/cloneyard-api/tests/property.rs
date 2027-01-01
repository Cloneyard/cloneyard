use cloneyard_api::MethodError;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::property::{
    Key, Property, ProposeError, SetError, SetParams, ShowError, ShowParams, Source, UnsetError,
    UnsetParams, Value,
};
use serde_json::{Value as Json, json};

fn text(text: &str) -> Value {
    Value::Text(text.to_owned())
}

fn list(names: &[&str]) -> Value {
    Value::List(names.iter().map(|name| (*name).to_owned()).collect())
}

fn set_errors() -> [SetError; 6] {
    [
        SetError::UnknownProject {
            name: "app".to_owned(),
        },
        SetError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
        SetError::UnknownKey {
            key: "tset".to_owned(),
            known: Key::ALL.to_vec(),
        },
        SetError::InvalidValue {
            key: Key::Test,
            expected: Key::Test.expected().to_owned(),
        },
        SetError::WrongLayer {
            key: Key::AllowedAccounts,
            layer: LayerKind::Repo,
            layers: vec![LayerKind::Project],
        },
        SetError::UnknownAccount {
            name: "work".to_owned(),
        },
    ]
}

#[test]
fn a_key_reads_back_from_the_text_it_shows_as_and_serializes_as() {
    for key in Key::ALL {
        let shown = key.to_string();

        assert_eq!(shown.parse::<Key>(), Ok(key));
        assert_eq!(serde_json::to_value(key).unwrap(), json!(shown));
    }
    assert_eq!(
        Key::ALL.map(|key| key.to_string()),
        [
            "install",
            "test",
            "lint",
            "build",
            "branch",
            "account",
            "allowed-accounts",
            "attribution"
        ]
    );
    assert_eq!(
        "tset".parse::<Key>().unwrap_err().to_string(),
        "no property tset"
    );
}

#[test]
fn the_account_takes_no_repo_the_allowed_ones_a_project_and_any_other_key_every_layer() {
    let all = [LayerKind::Profile, LayerKind::Project, LayerKind::Repo];

    assert_eq!(
        Key::ALL.map(Key::layers),
        [
            &all[..],
            &all[..],
            &all[..],
            &all[..],
            &all[..],
            &all[..2],
            &all[1..2],
            &all[..],
        ]
    );
}

#[test]
fn a_command_is_one_line_without_the_whitespace_around_it() {
    for key in [Key::Install, Key::Test, Key::Lint, Key::Build] {
        assert_eq!(key.check(text(" npm ci ")), Some(text("npm ci")));
        assert_eq!(
            key.check(text("cargo test -- --nocapture")),
            Some(text("cargo test -- --nocapture"))
        );
        for refused in [
            text(""),
            text(" \t"),
            text("cargo test\ncargo clippy"),
            text("make\rmake install"),
            list(&["cargo test"]),
        ] {
            assert_eq!(key.check(refused.clone()), None, "{key} {refused:?}");
        }
    }
}

#[test]
fn a_branch_is_a_name_git_takes_for_a_branch() {
    for name in [
        "main",
        "origin/main",
        "feature/x",
        "release-1.2",
        "ünï",
        "@",
    ] {
        assert_eq!(Key::Branch.check(text(name)), Some(text(name)), "{name}");
    }
    for name in [
        "", "-x", "a b", "a\tb", "a\u{7f}b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\\b", "a..b",
        "a@{1}", "a/", "a.", "a.lock",
    ] {
        assert_eq!(Key::Branch.check(text(name)), None, "{name:?}");
    }
    assert_eq!(Key::Branch.check(list(&["main"])), None);
}

#[test]
fn an_account_is_a_name_and_the_allowed_ones_a_list_of_one_or_more_without_repeats() {
    assert_eq!(Key::Account.check(text("personal")), Some(text("personal")));
    assert_eq!(Key::Account.check(text("")), None);
    assert_eq!(Key::Account.check(list(&["personal"])), None);
    assert_eq!(
        Key::AllowedAccounts.check(list(&["work", "personal", "work"])),
        Some(list(&["work", "personal"]))
    );
    for refused in [list(&[]), list(&["work", ""]), text("work")] {
        assert_eq!(
            Key::AllowedAccounts.check(refused.clone()),
            None,
            "{refused:?}"
        );
    }
}

#[test]
fn the_attribution_is_on_or_off() {
    for switch in ["on", "off"] {
        assert_eq!(Key::Attribution.check(text(switch)), Some(text(switch)));
    }
    for refused in [text(""), text("Off"), text("false"), list(&["off"])] {
        assert_eq!(Key::Attribution.check(refused.clone()), None, "{refused:?}");
    }
}

#[test]
fn a_value_is_a_text_or_a_list_of_texts_in_json() {
    assert_eq!(
        serde_json::to_value(text("npm ci")).unwrap(),
        json!("npm ci")
    );
    assert_eq!(
        serde_json::to_value(list(&["personal", "work"])).unwrap(),
        json!(["personal", "work"])
    );
    assert_eq!(
        serde_json::from_value::<Value>(json!(["personal"])).unwrap(),
        list(&["personal"])
    );
    assert!(serde_json::from_value::<Value>(json!(7)).is_err());
}

#[test]
fn a_property_names_its_source_or_has_null_for_a_key_no_layer_sets() {
    let set = Property {
        key: Key::Test,
        value: Some(text("cargo test")),
        source: Some(Source {
            kind: LayerKind::Repo,
            name: Some("web".to_owned()),
        }),
    };
    let unset = Property {
        key: Key::Lint,
        value: None,
        source: None,
    };

    assert_eq!(
        serde_json::to_value([set, unset]).unwrap(),
        json!([
            {"key": "test", "value": "cargo test", "source": {"kind": "repo", "name": "web"}},
            {"key": "lint", "value": null, "source": null},
        ])
    );
}

#[test]
fn the_params_of_property_set_leave_out_the_project_and_repo_of_the_profile_and_refuse_a_repo_without_its_project()
 {
    let params = SetParams {
        project: None,
        repo: None,
        key: "account".to_owned(),
        value: text("personal"),
    };

    let error =
        serde_json::from_value::<SetParams>(json!({"repo": "web", "key": "test", "value": "x"}))
            .unwrap_err();

    assert_eq!(
        serde_json::to_value(params).unwrap(),
        json!({"key": "account", "value": "personal"})
    );
    assert_eq!(error.to_string(), "a repo needs its project");
}

#[test]
fn each_error_of_property_set_has_its_own_code_and_says_what_is_wrong() {
    let encoded: Vec<(i64, &str, Json, String)> = set_errors()
        .iter()
        .map(|error| {
            let (code, data) = error.encode().unwrap();
            (code.code, code.message, data, error.to_string())
        })
        .collect();

    assert_eq!(
        encoded,
        [
            (
                1600,
                "No such project",
                json!({"name": "app"}),
                "no project app".to_owned()
            ),
            (
                1601,
                "No such repo in the project",
                json!({"project": "app", "name": "web"}),
                "no repo web in project app".to_owned()
            ),
            (
                1602,
                "No such property",
                json!({
                    "key": "tset",
                    "known": ["install", "test", "lint", "build", "branch", "account", "allowed-accounts", "attribution"]
                }),
                "no property tset; the properties are install, test, lint, build, branch, account, allowed-accounts, attribution".to_owned()
            ),
            (
                1603,
                "Invalid value for the property",
                json!({"key": "test", "expected": "a command on one line"}),
                "test takes a command on one line".to_owned()
            ),
            (
                1604,
                "Property can't be set on this layer",
                json!({"key": "allowed-accounts", "layer": "repo", "layers": ["project"]}),
                "allowed-accounts can't be set on a repo, only on a project".to_owned()
            ),
            (
                1605,
                "No such account",
                json!({"name": "work"}),
                "no account work".to_owned()
            ),
        ]
    );
}

#[test]
fn each_error_of_property_set_decodes_from_its_code_and_data() {
    for error in set_errors() {
        let (code, data) = error.encode().unwrap();

        let decoded = SetError::decode(code.code, Some(data)).unwrap().unwrap();

        assert_eq!(decoded, error);
    }
}

#[test]
fn the_params_of_property_show_leave_out_the_layers_not_asked_for_and_refuse_a_repo_without_its_project()
 {
    let params = [
        ShowParams::default(),
        ShowParams {
            project: Some("app".to_owned()),
            repo: None,
        },
        ShowParams {
            project: Some("app".to_owned()),
            repo: Some("web".to_owned()),
        },
    ];

    let error = serde_json::from_value::<ShowParams>(json!({"repo": "web"})).unwrap_err();

    assert_eq!(
        params.map(|params| serde_json::to_value(params).unwrap()),
        [
            json!({}),
            json!({"project": "app"}),
            json!({"project": "app", "repo": "web"}),
        ]
    );
    assert_eq!(error.to_string(), "a repo needs its project");
}

#[test]
fn each_error_of_property_show_has_the_code_of_property_set_for_the_same_error() {
    let errors = [
        ShowError::UnknownProject {
            name: "app".to_owned(),
        },
        ShowError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
    ];

    for (error, set) in errors.iter().zip(set_errors()) {
        let (code, data) = error.encode().unwrap();

        assert_eq!(Some((code, data.clone())), set.encode());
        assert_eq!(error.to_string(), set.to_string());
        assert_eq!(
            ShowError::decode(code.code, Some(data)).unwrap().unwrap(),
            *error
        );
    }
}

#[test]
fn the_params_of_property_unset_leave_out_the_project_and_repo_of_the_profile_and_refuse_a_repo_without_its_project()
 {
    let params = UnsetParams {
        project: Some("app".to_owned()),
        repo: None,
        key: "test".to_owned(),
    };

    let error =
        serde_json::from_value::<UnsetParams>(json!({"repo": "web", "key": "test"})).unwrap_err();

    assert_eq!(
        serde_json::to_value(params).unwrap(),
        json!({"project": "app", "key": "test"})
    );
    assert_eq!(error.to_string(), "a repo needs its project");
}

#[test]
fn each_error_of_property_unset_has_the_code_of_property_set_for_the_same_error() {
    let errors = [
        UnsetError::UnknownProject {
            name: "app".to_owned(),
        },
        UnsetError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
        UnsetError::UnknownKey {
            key: "tset".to_owned(),
            known: Key::ALL.to_vec(),
        },
    ];

    for (error, set) in errors.iter().zip(set_errors()) {
        let (code, data) = error.encode().unwrap();

        assert_eq!(Some((code, data.clone())), set.encode());
        assert_eq!(error.to_string(), set.to_string());
        assert_eq!(
            UnsetError::decode(code.code, Some(data)).unwrap().unwrap(),
            *error
        );
    }
}

#[test]
fn each_error_of_property_propose_has_its_code_and_says_what_is_wrong() {
    let errors = [
        ProposeError::UnknownProject {
            name: "app".to_owned(),
        },
        ProposeError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
        ProposeError::NotScanned {
            project: "app".to_owned(),
            repo: "web".to_owned(),
        },
    ];

    for (error, set) in errors[..2].iter().zip(set_errors()) {
        assert_eq!(error.encode(), set.encode());
        assert_eq!(error.to_string(), set.to_string());
    }
    let (code, data) = errors[2].encode().unwrap();
    assert_eq!(
        (code.code, code.message, data.clone()),
        (
            1606,
            "Repo has no scan",
            json!({"project": "app", "repo": "web"})
        )
    );
    assert_eq!(errors[2].to_string(), "repo web of project app has no scan");
    for error in errors {
        let (code, data) = error.encode().unwrap();

        assert_eq!(
            ProposeError::decode(code.code, Some(data))
                .unwrap()
                .unwrap(),
            error
        );
    }
}
