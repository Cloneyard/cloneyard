use serde_json::{Value, json};

fn document() -> Value {
    serde_json::to_value(cloneyard_api::document()).unwrap()
}

fn method<'a>(document: &'a Value, name: &str) -> &'a Value {
    document["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|method| method["name"] == name)
        .unwrap_or_else(|| panic!("no method {name}"))
}

fn keys_named<'a>(value: &'a Value, names: &[&str], found: &mut Vec<&'a str>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if names.contains(&key.as_str()) {
                    found.push(key);
                }
                keys_named(value, names, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                keys_named(item, names, found);
            }
        }
        _ => {}
    }
}

#[test]
fn is_an_openrpc_1_4_1_document_with_the_crate_version() {
    let document = document();

    assert_eq!(document["openrpc"], "1.4.1");
    assert_eq!(document["info"]["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn lists_every_method_and_which_of_them_take_params() {
    let document = document();
    let methods = document["methods"].as_array().unwrap();

    let names: Vec<&Value> = methods.iter().map(|method| &method["name"]).collect();
    assert_eq!(
        names,
        [
            "system.ping",
            "system.version",
            "rpc.discover",
            "project.add",
            "project.list",
            "project.remove",
            "repo.add",
            "repo.remove",
            "repo.scan",
            "rules.show",
            "rules.set",
            "property.set",
            "property.show",
            "property.unset",
            "property.propose",
            "decision.add",
            "decision.list",
            "decision.accept",
            "decision.reject",
            "decision.supersede",
            "decision.search",
            "account.add",
            "account.list",
            "clone.run",
            "clone.list",
            "clone.show",
            "clone.send",
            "clone.stop",
            "clone.remove",
            "clone.attach",
            "clone.resize",
            "clone.events",
            "clone.handoff",
            "usage.projects",
            "usage.tools"
        ]
    );
    let with_params: Vec<&Value> = methods
        .iter()
        .filter(|method| method["params"] != json!([]))
        .map(|method| &method["name"])
        .collect();
    assert_eq!(
        with_params,
        [
            "project.add",
            "project.remove",
            "repo.add",
            "repo.remove",
            "repo.scan",
            "rules.show",
            "rules.set",
            "property.set",
            "property.show",
            "property.unset",
            "property.propose",
            "decision.add",
            "decision.list",
            "decision.accept",
            "decision.reject",
            "decision.supersede",
            "decision.search",
            "account.add",
            "clone.run",
            "clone.show",
            "clone.send",
            "clone.stop",
            "clone.remove",
            "clone.attach",
            "clone.resize",
            "clone.events",
            "clone.handoff",
            "usage.projects",
            "usage.tools"
        ]
    );
}

#[test]
fn describes_the_params_of_project_add_by_name() {
    let document = document();
    let add = method(&document, "project.add");

    assert_eq!(add["paramStructure"], "by-name");
    let params: Vec<(&Value, &Value, &Value)> = add["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"], &param["schema"]["type"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("name"), &Value::Null, &json!(["string", "null"])),
            (&json!("path"), &Value::Null, &json!(["string", "null"])),
        ]
    );
}

#[test]
fn lists_the_errors_of_project_add_with_their_codes_and_fields() {
    let document = document();

    let errors: Vec<(&Value, &Value, &Value)> = method(&document, "project.add")["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| {
            (
                &error["code"],
                &error["message"],
                &error["data"]["required"],
            )
        })
        .collect();

    assert_eq!(
        errors,
        [
            (
                &json!(1000),
                &json!("Path is not absolute"),
                &json!(["path"])
            ),
            (
                &json!(1001),
                &json!("Path is not in a git working tree"),
                &json!(["path"])
            ),
            (
                &json!(1002),
                &json!("Repo is already in a project"),
                &json!(["path", "project"])
            ),
            (
                &json!(1003),
                &json!("Project name is taken"),
                &json!(["name"])
            ),
            (
                &json!(1004),
                &json!("Repo's remote is already in a project"),
                &json!(["remote", "project", "repo"])
            ),
        ]
    );
}

#[test]
fn describes_repo_add_with_its_params_its_result_and_its_errors() {
    let document = document();
    let add = method(&document, "repo.add");

    let params: Vec<(&Value, &Value)> = add["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    let errors: Vec<(&Value, &Value)> = add["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| (&error["code"], &error["data"]["required"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("name"), &Value::Null),
            (&json!("path"), &json!(true)),
            (&json!("project"), &json!(true)),
        ]
    );
    assert_eq!(
        add["result"]["schema"],
        json!({"$ref": "#/components/schemas/Repo"})
    );
    assert_eq!(
        errors,
        [
            (&json!(1400), &json!(["name"])),
            (&json!(1401), &json!(["path"])),
            (&json!(1402), &json!(["path"])),
            (&json!(1403), &json!(["path", "project"])),
            (&json!(1404), &json!(["remote", "project", "repo"])),
            (&json!(1405), &json!(["project", "name"])),
        ]
    );
}

#[test]
fn describes_the_rules_methods_with_their_params_their_result_and_their_errors() {
    let document = document();
    let show = method(&document, "rules.show");

    let params: Vec<(&Value, &Value)> = show["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("project"), &Value::Null),
            (&json!("repo"), &Value::Null),
        ]
    );
    let set: Vec<(&Value, &Value)> = method(&document, "rules.set")["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    assert_eq!(
        set,
        [
            (&json!("project"), &Value::Null),
            (&json!("repo"), &Value::Null),
            (&json!("text"), &json!(true)),
        ]
    );
    for name in ["rules.show", "rules.set"] {
        assert_eq!(
            method(&document, name)["result"]["schema"],
            json!({"$ref": "#/components/schemas/Briefing"})
        );
        assert_eq!(
            errors(&document, name),
            [
                (json!(1500), json!("No such project"), json!(["name"])),
                (
                    json!(1501),
                    json!("No such repo in the project"),
                    json!(["project", "name"])
                ),
            ]
        );
    }
}

#[test]
fn describes_property_set_with_its_params_its_result_and_its_errors() {
    let document = document();
    let set = method(&document, "property.set");

    let params: Vec<(&Value, &Value)> = set["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("key"), &json!(true)),
            (&json!("project"), &Value::Null),
            (&json!("repo"), &Value::Null),
            (&json!("value"), &json!(true)),
        ]
    );
    assert_eq!(
        set["result"]["schema"],
        json!({"$ref": "#/components/schemas/Properties"})
    );
    assert_eq!(
        errors(&document, "property.set"),
        [
            (json!(1600), json!("No such project"), json!(["name"])),
            (
                json!(1601),
                json!("No such repo in the project"),
                json!(["project", "name"])
            ),
            (
                json!(1602),
                json!("No such property"),
                json!(["key", "known"])
            ),
            (
                json!(1603),
                json!("Invalid value for the property"),
                json!(["key", "expected"])
            ),
            (
                json!(1604),
                json!("Property can't be set on this layer"),
                json!(["key", "layer", "layers"])
            ),
            (json!(1605), json!("No such account"), json!(["name"])),
        ]
    );
    assert_eq!(
        document["components"]["schemas"]["PropertyKey"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| &key["const"])
            .collect::<Vec<_>>(),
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
}

#[test]
fn describes_property_show_with_its_params_its_result_and_its_errors() {
    let document = document();
    let show = method(&document, "property.show");

    let params: Vec<(&Value, &Value)> = show["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("project"), &Value::Null),
            (&json!("repo"), &Value::Null),
        ]
    );
    assert_eq!(
        show["result"]["schema"],
        json!({"$ref": "#/components/schemas/Properties"})
    );
    assert_eq!(
        errors(&document, "property.show"),
        [
            (json!(1600), json!("No such project"), json!(["name"])),
            (
                json!(1601),
                json!("No such repo in the project"),
                json!(["project", "name"])
            ),
        ]
    );
}

#[test]
fn describes_property_unset_with_its_params_its_result_and_its_errors() {
    let document = document();
    let unset = method(&document, "property.unset");

    let params: Vec<(&Value, &Value)> = unset["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();
    assert_eq!(
        params,
        [
            (&json!("key"), &json!(true)),
            (&json!("project"), &Value::Null),
            (&json!("repo"), &Value::Null),
        ]
    );
    assert_eq!(
        unset["result"]["schema"],
        json!({"$ref": "#/components/schemas/Properties"})
    );
    assert_eq!(
        errors(&document, "property.unset"),
        [
            (json!(1600), json!("No such project"), json!(["name"])),
            (
                json!(1601),
                json!("No such repo in the project"),
                json!(["project", "name"])
            ),
            (
                json!(1602),
                json!("No such property"),
                json!(["key", "known"])
            ),
        ]
    );
}

#[test]
fn describes_the_params_of_account_add_by_name() {
    let document = document();
    let add = method(&document, "account.add");

    assert_eq!(add["paramStructure"], "by-name");
    let params: Vec<(&Value, &Value, &Value)> = add["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"], &param["schema"]))
        .collect();
    assert_eq!(
        params,
        [
            (
                &json!("dir"),
                &json!(true),
                &json!({
                    "description": "The absolute path of the directory that holds the account's login on this node.",
                    "type": "string"
                })
            ),
            (
                &json!("name"),
                &json!(true),
                &json!({"description": "The name of the account.", "type": "string"})
            ),
            (
                &json!("provider"),
                &json!(true),
                &json!({"$ref": "#/components/schemas/Provider"})
            ),
        ]
    );
}

#[test]
fn lists_the_errors_of_account_add_with_their_codes_and_fields() {
    let document = document();

    let errors: Vec<(&Value, &Value, &Value)> = method(&document, "account.add")["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| {
            (
                &error["code"],
                &error["message"],
                &error["data"]["required"],
            )
        })
        .collect();

    assert_eq!(
        errors,
        [
            (
                &json!(1100),
                &json!("Directory is not an absolute path"),
                &json!(["dir"])
            ),
            (
                &json!(1101),
                &json!("Path is not a directory"),
                &json!(["dir"])
            ),
            (
                &json!(1102),
                &json!("Directory belongs to another account"),
                &json!(["dir", "account"])
            ),
            (
                &json!(1103),
                &json!("Account name is taken"),
                &json!(["name"])
            ),
        ]
    );
}

#[test]
fn describes_the_params_of_clone_run_by_name() {
    let document = document();

    let params: Vec<(&Value, &Value)> = method(&document, "clone.run")["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| (&param["name"], &param["required"]))
        .collect();

    assert_eq!(
        params,
        [
            (&json!("account"), &Value::Null),
            (&json!("from"), &Value::Null),
            (&json!("mode"), &Value::Null),
            (&json!("project"), &json!(true)),
            (&json!("prompt"), &Value::Null),
            (&json!("repo"), &Value::Null),
        ]
    );
}

#[test]
fn lists_the_errors_of_clone_run_with_their_codes_and_fields() {
    assert_eq!(
        errors(&document(), "clone.run"),
        [
            (json!(1200), json!("No such project"), json!(["name"])),
            (json!(1201), json!("No such account"), json!(["name"])),
            (
                json!(1204),
                json!("No sandbox for clones on this node"),
                json!(["config"])
            ),
            (
                json!(1207),
                json!("No prompt for a headless clone"),
                json!(["mode"])
            ),
            (
                json!(1210),
                json!("Project has no repo on this node"),
                json!(["project"])
            ),
            (
                json!(1211),
                json!("No such repo in the project"),
                json!(["project", "name"])
            ),
            (
                json!(1212),
                json!("Project has several repos"),
                json!(["project", "repos"])
            ),
            (
                json!(1213),
                json!("No account named and no default one"),
                json!(["project"])
            ),
            (
                json!(1214),
                json!("Project doesn't allow the account"),
                json!(["project", "account", "allowed"])
            ),
            (
                json!(1215),
                json!("Repo has no such branch"),
                json!(["repo", "branch"])
            ),
            (json!(1202), json!("No such clone"), json!(["handle"])),
            (
                json!(1216),
                json!("Clone has no handoff"),
                json!(["handle"])
            ),
            (
                json!(1217),
                json!("Handoff of the clone failed"),
                json!(["handle", "reason"])
            ),
            (
                json!(1218),
                json!("Clone is in another project"),
                json!(["handle", "clone_project", "project"])
            ),
        ]
    );
}

#[test]
fn lists_the_errors_of_the_clone_methods_with_their_codes_and_fields() {
    let document = document();
    let errors = |name: &str| errors(&document, name);

    assert_eq!(
        errors("clone.show"),
        [(json!(1202), json!("No such clone"), json!(["handle"]))]
    );
    assert_eq!(
        errors("clone.send"),
        [
            (json!(1202), json!("No such clone"), json!(["handle"])),
            (
                json!(1205),
                json!("Clone is in a turn"),
                json!(["handle", "state"])
            ),
            (
                json!(1206),
                json!("Clone has ended"),
                json!(["handle", "state"])
            ),
        ]
    );
    assert_eq!(
        errors("clone.stop"),
        [
            (json!(1202), json!("No such clone"), json!(["handle"])),
            (
                json!(1203),
                json!("Clone is not running"),
                json!(["handle", "state"])
            ),
        ]
    );
    for name in ["clone.events", "clone.handoff"] {
        assert_eq!(
            errors(name),
            [(json!(1202), json!("No such clone"), json!(["handle"]))]
        );
    }
}

/// The code, message and required fields of each error of method `name`.
fn errors(document: &Value, name: &str) -> Vec<(Value, Value, Value)> {
    method(document, name)["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| {
            (
                error["code"].clone(),
                error["message"].clone(),
                error["data"]["required"].clone(),
            )
        })
        .collect()
}

#[test]
fn lists_the_errors_of_clone_attach_and_clone_resize_with_their_codes_and_fields() {
    let document = document();
    let errors = |name: &str| errors(&document, name);

    let not_interactive = (
        json!(1208),
        json!("Clone is not interactive"),
        json!(["handle"]),
    );
    let ended = (
        json!(1206),
        json!("Clone has ended"),
        json!(["handle", "state"]),
    );
    assert_eq!(
        errors("clone.attach"),
        [
            (json!(1202), json!("No such clone"), json!(["handle"])),
            not_interactive.clone(),
            ended.clone(),
            (
                json!(1209),
                json!("Clone did not start again"),
                json!(["handle", "reason"])
            ),
        ]
    );
    assert_eq!(
        errors("clone.resize"),
        [
            (json!(1202), json!("No such clone"), json!(["handle"])),
            not_interactive,
            ended,
            (
                json!(1203),
                json!("Clone is not running"),
                json!(["handle", "state"])
            ),
        ]
    );
}

#[test]
fn describes_a_handle_as_ct_and_at_least_four_digits() {
    let document = document();

    assert_eq!(
        document["components"]["schemas"]["Handle"],
        json!({
            "description": "A clone's short name on its node, such as `CT-0042`.",
            "type": "string",
            "pattern": "^CT-[0-9]{4,}$"
        })
    );
    assert_eq!(
        method(&document, "clone.show")["params"][0]["schema"],
        json!({"$ref": "#/components/schemas/Handle"})
    );
}

#[test]
fn names_the_provider_by_its_cli_name() {
    let document = document();

    assert_eq!(
        document["components"]["schemas"]["Provider"]["oneOf"],
        json!([{
            "const": "claude-code",
            "description": "Claude Code, which keeps each login in a config directory of its own.",
            "type": "string"
        }])
    );
}

#[test]
fn results_refer_to_shared_schemas_in_components() {
    let document = document();

    assert_eq!(
        method(&document, "system.ping")["result"]["schema"],
        json!({"$ref": "#/components/schemas/PingResult"})
    );
    assert_eq!(
        method(&document, "system.version")["result"]["schema"],
        json!({"$ref": "#/components/schemas/VersionResult"})
    );
    assert_eq!(
        method(&document, "project.add")["result"]["schema"],
        json!({"$ref": "#/components/schemas/Project"})
    );
    assert_eq!(
        method(&document, "account.list")["result"]["schema"],
        json!({"$ref": "#/components/schemas/AccountListResult"})
    );
    let schemas: Vec<&String> = document["components"]["schemas"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(
        schemas,
        [
            "Account",
            "AccountListResult",
            "Briefing",
            "Capped_CodeDir",
            "Capped_Doc",
            "Capped_Manifest",
            "Capped_RepoCommand",
            "Capped_Workflow",
            "Capped_string",
            "Ci",
            "Clone",
            "CloneEventsResult",
            "CloneHandoffResult",
            "CloneListResult",
            "CodeDir",
            "CommandKind",
            "Decision",
            "DecisionListResult",
            "DecisionNumber",
            "DecisionSearchResult",
            "DecisionStatus",
            "Doc",
            "Handle",
            "Handoff",
            "HandoffItem",
            "HandoffState",
            "History",
            "HookEvent",
            "Layer",
            "LayerKind",
            "Licence",
            "ListResult",
            "Manifest",
            "Mode",
            "PingResult",
            "Project",
            "ProjectUsage",
            "Properties",
            "Property",
            "PropertyCandidate",
            "PropertyKey",
            "PropertyProposal",
            "PropertySource",
            "PropertyValue",
            "Proposals",
            "Provider",
            "Removed",
            "Repo",
            "RepoCommand",
            "RepoScanResult",
            "Session",
            "State",
            "ToolUsage",
            "Unsearched",
            "Usage",
            "UsageProjectsResult",
            "UsageToolsResult",
            "VersionResult",
            "Workflow",
        ]
    );
}

#[test]
fn leaves_no_schema_or_definitions_key() {
    let document = document();
    let mut found = Vec::new();

    keys_named(&document, &["$schema", "definitions"], &mut found);

    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn describes_a_method_without_params_or_errors_without_a_param_structure_or_errors() {
    let document = document();

    assert_eq!(
        *method(&document, "system.ping"),
        json!({
            "name": "system.ping",
            "summary": "Returns the node id, to check that the daemon answers",
            "params": [],
            "result": {
                "name": "PingResult",
                "schema": {"$ref": "#/components/schemas/PingResult"}
            }
        })
    );
}

#[test]
fn describes_rpc_discover_as_the_openrpc_spec_does() {
    let document = document();

    assert_eq!(
        *method(&document, "rpc.discover"),
        json!({
            "name": "rpc.discover",
            "description": "Returns an OpenRPC schema as a description of this service",
            "params": [],
            "result": {
                "name": "OpenRPC Schema",
                "schema": {
                    "$ref": "https://raw.githubusercontent.com/open-rpc/meta-schema/master/schema.json"
                }
            }
        })
    );
}

#[test]
fn describes_the_decision_methods_with_their_results_and_the_codes_of_their_errors() {
    let document = document();

    let described: Vec<(&str, &Value, Vec<i64>)> = [
        "decision.add",
        "decision.list",
        "decision.accept",
        "decision.reject",
        "decision.supersede",
        "decision.search",
    ]
    .into_iter()
    .map(|name| {
        let codes = errors(&document, name)
            .into_iter()
            .map(|(code, ..)| code.as_i64().unwrap())
            .collect();
        let result = &method(&document, name)["result"]["schema"]["$ref"];
        (name, result, codes)
    })
    .collect();

    let decision = json!("#/components/schemas/Decision");
    let list = json!("#/components/schemas/DecisionListResult");
    let search = json!("#/components/schemas/DecisionSearchResult");
    assert_eq!(
        described,
        [
            ("decision.add", &decision, vec![1700, 1701, 1702, 1703]),
            ("decision.list", &list, vec![1700, 1702]),
            (
                "decision.accept",
                &decision,
                vec![1700, 1702, 1704, 1705, 1706]
            ),
            ("decision.reject", &decision, vec![1700, 1702, 1704, 1705]),
            (
                "decision.supersede",
                &decision,
                vec![1700, 1702, 1703, 1704, 1705, 1706]
            ),
            ("decision.search", &search, vec![1700, 1702]),
        ]
    );
}
