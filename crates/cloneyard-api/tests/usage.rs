use cloneyard_api::MethodError;
use cloneyard_api::clone::Usage;
use cloneyard_api::usage::{
    ProjectUsage, ProjectsError, ProjectsParams, ProjectsResult, ToolUsage, ToolsError,
    ToolsParams, ToolsResult,
};
use serde_json::json;

#[test]
fn an_unknown_project_has_the_same_code_in_both_methods_and_names_the_project() {
    let name = "app".to_owned();
    let of_tools = ToolsError::UnknownProject { name: name.clone() };
    let of_projects = ProjectsError::UnknownProject { name };

    let texts = [of_tools.to_string(), of_projects.to_string()];
    let encoded = [of_tools.encode().unwrap(), of_projects.encode().unwrap()];

    assert_eq!(texts, ["no project app", "no project app"]);
    for (code, data) in encoded {
        assert_eq!((code.code, code.message), (1300, "No such project"));
        assert_eq!(data, json!({"name": "app"}));
    }
}

#[test]
fn a_projects_usage_goes_on_the_wire_by_what_used_it() {
    let params = ProjectsParams {
        since: 1_764_000_000_000,
        project: None,
    };
    let clones = Usage {
        input_tokens: 2,
        output_tokens: 10,
        cache_read_tokens: 28_000,
        cache_creation_tokens: 6_200,
        cost_usd_micros: 6_700,
    };
    let result = ProjectsResult {
        projects: vec![ProjectUsage {
            project: "app".to_owned(),
            clones,
            handoffs: Usage::default(),
            decisions: Usage::default(),
        }],
    };

    let json = serde_json::to_value(&result).unwrap();

    let nothing = json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_read_tokens": 0,
        "cache_creation_tokens": 0,
        "cost_usd_micros": 0,
    });
    assert_eq!(
        json,
        json!({"projects": [{
            "project": "app",
            "clones": {
                "input_tokens": 2,
                "output_tokens": 10,
                "cache_read_tokens": 28_000,
                "cache_creation_tokens": 6_200,
                "cost_usd_micros": 6_700,
            },
            "handoffs": nothing,
            "decisions": nothing,
        }]})
    );
    assert_eq!(
        serde_json::from_value::<ProjectsResult>(json).unwrap(),
        result
    );
    assert_eq!(
        serde_json::to_value(params).unwrap(),
        json!({"since": 1_764_000_000_000_i64})
    );
}

#[test]
fn the_params_leave_out_a_project_they_have_none_of() {
    let every = ToolsParams {
        since: 1_764_000_000_000,
        project: None,
    };
    let one = ToolsParams {
        project: Some("app".to_owned()),
        ..every.clone()
    };

    let json = [every, one].map(|params| serde_json::to_value(params).unwrap());

    assert_eq!(
        json,
        [
            json!({"since": 1_764_000_000_000_i64}),
            json!({"since": 1_764_000_000_000_i64, "project": "app"}),
        ]
    );
}

#[test]
fn a_tool_without_a_command_path_or_result_size_goes_on_the_wire_with_nulls() {
    let result = ToolsResult {
        tools: vec![
            ToolUsage {
                tool: "Bash".to_owned(),
                command: Some("gh api".to_owned()),
                path: None,
                calls: 41,
                average_result_tokens: Some(11_200),
                errors: 6,
                retries: 5,
                denials: 0,
            },
            ToolUsage {
                tool: "TodoWrite".to_owned(),
                command: None,
                path: None,
                calls: 2,
                average_result_tokens: None,
                errors: 0,
                retries: 0,
                denials: 2,
            },
        ],
    };

    let json = serde_json::to_value(&result).unwrap();

    assert_eq!(
        json,
        json!({"tools": [
            {
                "tool": "Bash",
                "command": "gh api",
                "path": null,
                "calls": 41,
                "average_result_tokens": 11_200,
                "errors": 6,
                "retries": 5,
                "denials": 0,
            },
            {
                "tool": "TodoWrite",
                "command": null,
                "path": null,
                "calls": 2,
                "average_result_tokens": null,
                "errors": 0,
                "retries": 0,
                "denials": 2,
            },
        ]})
    );
    assert_eq!(serde_json::from_value::<ToolsResult>(json).unwrap(), result);
}
