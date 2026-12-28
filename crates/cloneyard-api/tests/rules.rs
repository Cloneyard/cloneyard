use cloneyard_api::MethodError;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::rules::{Briefing, Layer, LayerError, SetParams, ShowParams};
use serde_json::{Value, json};

fn errors() -> [LayerError; 2] {
    [
        LayerError::UnknownProject {
            name: "app".to_owned(),
        },
        LayerError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
    ]
}

#[test]
fn each_error_of_the_rules_methods_has_its_own_code_and_names_the_project_or_the_repo() {
    let encoded: Vec<(i64, &str, Value, String)> = errors()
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
                1500,
                "No such project",
                json!({"name": "app"}),
                "no project app".to_owned()
            ),
            (
                1501,
                "No such repo in the project",
                json!({"project": "app", "name": "web"}),
                "no repo web in project app".to_owned()
            ),
        ]
    );
}

#[test]
fn each_error_of_the_rules_methods_decodes_from_its_code_and_data() {
    for error in errors() {
        let (code, data) = error.encode().unwrap();

        let decoded = LayerError::decode(code.code, Some(data)).unwrap().unwrap();

        assert_eq!(decoded, error);
    }
}

#[test]
fn the_params_of_rules_show_leave_out_the_layers_not_asked_for() {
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

    assert_eq!(
        params.map(|params| serde_json::to_value(params).unwrap()),
        [
            json!({}),
            json!({"project": "app"}),
            json!({"project": "app", "repo": "web"}),
        ]
    );
}

#[test]
fn the_params_of_rules_show_refuse_a_repo_without_its_project() {
    let error = serde_json::from_value::<ShowParams>(json!({"repo": "web"})).unwrap_err();

    assert_eq!(error.to_string(), "a repo needs its project");
}

#[test]
fn the_params_of_rules_set_leave_out_the_project_and_repo_of_the_profile() {
    let params = SetParams {
        project: None,
        repo: None,
        text: "Answer in Polish.".to_owned(),
    };

    assert_eq!(
        serde_json::to_value(params).unwrap(),
        json!({"text": "Answer in Polish."})
    );
}

#[test]
fn the_params_of_rules_set_refuse_a_repo_without_its_project() {
    let error =
        serde_json::from_value::<SetParams>(json!({"repo": "web", "text": ""})).unwrap_err();

    assert_eq!(error.to_string(), "a repo needs its project");
}

#[test]
fn a_briefing_names_each_layer_by_its_kind_and_the_profile_by_null() {
    let briefing = Briefing {
        text: "# Rules".to_owned(),
        commands: 0,
        scan: 0,
        decisions: 164,
        handoff: 0,
        layers: vec![
            Layer {
                kind: LayerKind::Profile,
                name: None,
                text: "Answer in Polish.".to_owned(),
                tokens: 5,
            },
            Layer {
                kind: LayerKind::Repo,
                name: Some("web".to_owned()),
                text: String::new(),
                tokens: 0,
            },
        ],
        tokens: 2,
        budget: 2000,
    };

    assert_eq!(serde_json::to_value(&briefing).unwrap()["commands"], 0);
    assert_eq!(
        serde_json::to_value(briefing).unwrap()["layers"],
        json!([
            {"kind": "profile", "name": null, "text": "Answer in Polish.", "tokens": 5},
            {"kind": "repo", "name": "web", "text": "", "tokens": 0},
        ])
    );
}
