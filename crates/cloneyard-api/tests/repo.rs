use cloneyard_api::MethodError;
use cloneyard_api::clone::Handle;
use cloneyard_api::repo::{
    AddError, CommandKind, RemoveError, RemoveParams, RepoCommand, ScanError, normalize,
};
use serde_json::{Value, json};

fn errors() -> [AddError; 6] {
    [
        AddError::UnknownProject {
            name: "web".to_owned(),
        },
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
        AddError::RemoteTaken {
            remote: "github.com/acme/app".to_owned(),
            project: "web".to_owned(),
            repo: "app".to_owned(),
        },
        AddError::NameTaken {
            project: "crm".to_owned(),
            name: "backend".to_owned(),
        },
    ]
}

#[test]
fn each_error_of_repo_add_has_its_own_code_and_its_fields_as_data() {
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
            (1400, "No such project", json!({"name": "web"})),
            (1401, "Path is not absolute", json!({"path": "app"})),
            (
                1402,
                "Path is not in a git working tree",
                json!({"path": "/tmp/notes"})
            ),
            (
                1403,
                "Repo is already in a project",
                json!({"path": "/code/app", "project": "web"})
            ),
            (
                1404,
                "Repo's remote is already in a project",
                json!({"remote": "github.com/acme/app", "project": "web", "repo": "app"})
            ),
            (
                1405,
                "Repo name is taken in the project",
                json!({"project": "crm", "name": "backend"})
            ),
        ]
    );
}

#[test]
fn each_error_of_repo_add_decodes_from_its_code_and_data() {
    for error in errors() {
        let (code, data) = error.encode().unwrap();

        let decoded = AddError::decode(code.code, Some(data)).unwrap().unwrap();

        assert_eq!(decoded, error);
    }
}

#[test]
fn the_errors_of_repo_add_name_the_project_the_path_or_the_repo() {
    let messages: Vec<String> = errors().iter().map(ToString::to_string).collect();

    assert_eq!(
        messages,
        [
            "no project web",
            "app is not an absolute path",
            "/tmp/notes is not in a git working tree",
            "/code/app is already in project web",
            "github.com/acme/app is already in project web as repo app",
            "project crm already has a repo backend",
        ]
    );
}

fn scan_errors() -> [ScanError; 3] {
    [
        ScanError::PathNotAbsolute {
            path: "app".to_owned(),
        },
        ScanError::NotInWorkTree {
            path: "/tmp/notes".to_owned(),
        },
        ScanError::FilesMissing {
            path: "/code/app".to_owned(),
        },
    ]
}

#[test]
fn the_errors_of_repo_scan_share_the_codes_of_repo_add_and_name_the_path() {
    let encoded: Vec<(i64, &str, String)> = scan_errors()
        .iter()
        .map(|error| {
            let (code, _) = error.encode().unwrap();
            (code.code, code.message, error.to_string())
        })
        .collect();

    assert_eq!(
        encoded,
        [
            (
                1401,
                "Path is not absolute",
                "app is not an absolute path".to_owned()
            ),
            (
                1402,
                "Path is not in a git working tree",
                "/tmp/notes is not in a git working tree".to_owned()
            ),
            (
                1406,
                "Repo lacks files of its commit",
                "/code/app is a partial clone without the files of its commit".to_owned()
            ),
        ]
    );
}

#[test]
fn each_error_of_repo_scan_decodes_from_its_code_and_data() {
    for error in scan_errors() {
        let (code, data) = error.encode().unwrap();

        let decoded = ScanError::decode(code.code, Some(data)).unwrap().unwrap();

        assert_eq!(decoded, error);
    }
}

#[test]
fn a_command_kept_before_commands_named_their_script_reads_without_one() {
    let kept = json!({"kind": "test", "command": "cargo test", "source": "Cargo.toml"});

    let command: RepoCommand = serde_json::from_value(kept).unwrap();

    assert_eq!(
        command,
        RepoCommand {
            kind: CommandKind::Test,
            command: "cargo test".to_owned(),
            source: "Cargo.toml".to_owned(),
            script: None,
        }
    );
}

#[test]
fn normalizes_the_ssh_and_https_urls_of_one_remote_alike() {
    let urls = [
        "git@github.com:Cloneyard/cloneyard.git",
        "github.com:Cloneyard/cloneyard",
        "ssh://git@github.com/Cloneyard/cloneyard.git",
        "ssh://git@GitHub.com:22/Cloneyard/cloneyard",
        "git+ssh://git@github.com/Cloneyard/cloneyard.git",
        "https://github.com/Cloneyard/cloneyard",
        "https://x-access-token:ghp_secret@github.com/Cloneyard/cloneyard.git/",
        "HTTP://github.com/Cloneyard/cloneyard/",
        "git://github.com/Cloneyard/cloneyard.git",
    ];

    for url in urls {
        assert_eq!(
            normalize(url).as_deref(),
            Some("github.com/Cloneyard/cloneyard"),
            "{url}"
        );
    }
}

#[test]
fn drops_the_port_and_keeps_the_case_of_the_path() {
    assert_eq!(
        [
            "ssh://git@gitlab.example.com:2222/crm/Backend.git",
            "https://gitlab.example.com/crm/Backend",
            "https://gitlab.example.com/crm/backend",
        ]
        .map(normalize),
        [
            Some("gitlab.example.com/crm/Backend".to_owned()),
            Some("gitlab.example.com/crm/Backend".to_owned()),
            Some("gitlab.example.com/crm/backend".to_owned()),
        ]
    );
}

#[test]
fn gives_no_remote_for_a_local_url_or_another_form() {
    let urls = [
        "/srv/git/crm.git",
        "../crm.git",
        "crm",
        "./a:b",
        "file:///srv/git/crm.git",
        "hg::https://example.com/crm",
        "https://example.com",
        "git@example.com:",
        ":crm.git",
    ];

    for url in urls {
        assert_eq!(normalize(url), None, "{url}");
    }
}

#[test]
fn a_refused_removal_of_a_repo_has_its_own_code_and_names_the_clones_to_remove() {
    let (project, name) = ("shop".to_owned(), "web".to_owned());
    let errors = [
        RemoveError::UnknownProject {
            name: project.clone(),
        },
        RemoveError::UnknownRepo {
            project: project.clone(),
            name: name.clone(),
        },
        RemoveError::HasClones {
            project,
            name,
            clones: vec![Handle::new(1)],
        },
    ];

    let encoded = errors.clone().map(|error| {
        let (code, data) = error.encode().unwrap();
        (code.code, data)
    });
    assert_eq!(
        encoded,
        [
            (1400, json!({"name": "shop"})),
            (1407, json!({"project": "shop", "name": "web"})),
            (
                1408,
                json!({"project": "shop", "name": "web", "clones": ["CT-0001"]})
            ),
        ]
    );
    assert_eq!(
        errors.map(|error| error.to_string()),
        [
            "no project shop",
            "no repo web in project shop",
            "repo web of project shop still has clones; \
             remove them first with cy clone rm CT-0001",
        ]
    );
}

#[test]
fn a_removal_of_a_repo_is_no_dry_run_unless_it_says_so() {
    let params = json!({"project": "shop", "name": "web"});

    let params: RemoveParams = serde_json::from_value(params).unwrap();

    assert!(!params.dry_run);
}
