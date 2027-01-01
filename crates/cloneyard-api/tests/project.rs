use cloneyard_api::MethodError;
use cloneyard_api::clone::Handle;
use cloneyard_api::project::{AddError, AddParams, RemoveError, RemoveParams};
use serde_json::{Value, json};

fn errors() -> [AddError; 5] {
    [
        AddError::PathNotAbsolute {
            path: "app".to_owned(),
        },
        AddError::NotInWorkTree {
            path: "/tmp/notes".to_owned(),
        },
        AddError::RepoTaken {
            path: "/code/app".to_owned(),
            project: "web".to_owned(),
        },
        AddError::NameTaken {
            name: "app".to_owned(),
        },
        AddError::RemoteTaken {
            remote: "github.com/acme/app".to_owned(),
            project: "web".to_owned(),
            repo: "app".to_owned(),
        },
    ]
}

#[test]
fn each_error_of_project_add_has_its_own_code_and_its_fields_as_data() {
    let encoded: Vec<(i64, &str, Value)> = errors()
        .iter()
        .map(|error| {
            let (code, data) = error.encode().unwrap();
            (code.code, code.message, data)
        })
        .collect();

    assert_eq!(
        encoded,
        [
            (1000, "Path is not absolute", json!({"path": "app"})),
            (
                1001,
                "Path is not in a git working tree",
                json!({"path": "/tmp/notes"})
            ),
            (
                1002,
                "Repo is already in a project",
                json!({"path": "/code/app", "project": "web"})
            ),
            (1003, "Project name is taken", json!({"name": "app"})),
            (
                1004,
                "Repo's remote is already in a project",
                json!({"remote": "github.com/acme/app", "project": "web", "repo": "app"})
            ),
        ]
    );
}

#[test]
fn each_error_of_project_add_decodes_from_its_code_and_data() {
    for error in errors() {
        let (code, data) = error.encode().unwrap();

        let decoded = AddError::decode(code.code, Some(data)).unwrap().unwrap();

        assert_eq!(decoded, error);
    }
}

#[test]
fn the_errors_of_project_add_name_the_path_or_the_project() {
    let messages: Vec<String> = errors().iter().map(ToString::to_string).collect();

    assert_eq!(
        messages,
        [
            "app is not an absolute path",
            "/tmp/notes is not in a git working tree",
            "/code/app is already in project web",
            "project app already exists",
            "github.com/acme/app is already in project web as repo app",
        ]
    );
}

#[test]
fn the_params_of_project_add_leave_out_a_missing_name_or_path() {
    let params = [
        AddParams {
            path: Some("/code/app".to_owned()),
            name: None,
        },
        AddParams {
            path: None,
            name: Some("crm".to_owned()),
        },
    ];

    assert_eq!(
        params.map(|params| serde_json::to_value(params).unwrap()),
        [json!({"path": "/code/app"}), json!({"name": "crm"})]
    );
}

#[test]
fn the_params_of_project_add_need_a_name_or_a_path() {
    let error = serde_json::from_value::<AddParams>(json!({})).unwrap_err();

    assert_eq!(error.to_string(), "a project needs a name or a path");
}

#[test]
fn a_refused_removal_of_a_project_has_its_own_code_and_names_the_clones_to_remove() {
    let errors = [
        RemoveError::UnknownProject {
            name: "shop".to_owned(),
        },
        RemoveError::HasClones {
            name: "shop".to_owned(),
            clones: vec![Handle::new(1), Handle::new(12)],
        },
    ];

    let encoded = errors.clone().map(|error| {
        let (code, data) = error.encode().unwrap();
        (code.code, data)
    });
    assert_eq!(
        encoded,
        [
            (1005, json!({"name": "shop"})),
            (
                1006,
                json!({"name": "shop", "clones": ["CT-0001", "CT-0012"]})
            ),
        ]
    );
    assert_eq!(
        errors.map(|error| error.to_string()),
        [
            "no project shop",
            "project shop still has clones; remove them first with cy clone rm CT-0001 CT-0012",
        ]
    );
}

#[test]
fn a_removal_of_a_project_is_no_dry_run_unless_it_says_so() {
    let params: RemoveParams = serde_json::from_value(json!({"name": "shop"})).unwrap();

    assert!(!params.dry_run);
}
