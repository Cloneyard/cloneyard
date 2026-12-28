use cloneyard_api::MethodError;
use cloneyard_api::decision::{
    AcceptError, AddError, AddParams, ListParams, Number, RejectError, Status, SupersedeError,
};
use regex::Regex;
use serde_json::{Value, json};

#[test]
fn a_number_prints_as_d_and_a_number_and_reads_as_people_type_it() {
    let schema = schemars::schema_for!(Number);
    let pattern = Regex::new(schema.as_value()["pattern"].as_str().unwrap()).unwrap();

    let printed = [1, 42].map(|number| Number::new(number).to_string());
    let read = ["D-42", "d-42", "D-042"].map(str::parse::<Number>);

    assert_eq!(printed, ["D-1", "D-42"]);
    assert!(printed.iter().all(|text| pattern.is_match(text)));
    assert!(read.iter().all(|read| *read == Ok(Number::new(42))));
}

#[test]
fn a_number_refuses_what_is_not_d_and_a_number() {
    for text in ["", "D-", "D3", "3", "CT-3", "D-3a", "D--3", "D-99999999999"] {
        let error = text.parse::<Number>().unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("invalid decision {text:?}: a decision is D- and a number, such as D-3")
        );
    }
}

#[test]
fn the_params_leave_out_the_project_and_the_repo_that_are_not_named() {
    let add = AddParams {
        project: None,
        repo: None,
        text: "Dates in the API are UTC.".to_owned(),
    };

    assert_eq!(
        serde_json::to_value(add).unwrap(),
        json!({"text": "Dates in the API are UTC."})
    );
    assert_eq!(
        serde_json::from_value::<ListParams>(json!({})).unwrap(),
        ListParams::default()
    );
}

/// The code, the fields and the text of `error`, which decodes back from them.
fn encoded<E: MethodError + PartialEq>(error: &E) -> (i64, Value, String) {
    let (code, data) = error.encode().unwrap();
    let decoded = E::decode(code.code, Some(data.clone())).unwrap().unwrap();
    assert_eq!(&decoded, error);
    (code.code, data, error.to_string())
}

#[test]
fn each_error_of_decision_add_has_its_own_code_and_says_what_is_wrong() {
    let no_project = |projects: &[&str]| AddError::NoProject {
        projects: projects.iter().map(|name| (*name).to_owned()).collect(),
    };
    let invalid = |characters| AddError::InvalidText {
        characters,
        limit: 500,
    };

    let errors = [
        AddError::UnknownProject {
            name: "app".to_owned(),
        },
        AddError::UnknownRepo {
            project: "app".to_owned(),
            name: "web".to_owned(),
        },
        no_project(&[]),
        no_project(&["app", "crm"]),
        invalid(0),
        invalid(501),
    ]
    .map(|error| encoded(&error));

    assert_eq!(
        errors,
        [
            (1700, json!({"name": "app"}), "no project app"),
            (
                1701,
                json!({"project": "app", "name": "web"}),
                "no repo web in project app"
            ),
            (1702, json!({"projects": []}), "this node has no project"),
            (
                1702,
                json!({"projects": ["app", "crm"]}),
                "this node has several projects, pick one: app, crm"
            ),
            (
                1703,
                json!({"characters": 0, "limit": 500}),
                "a decision needs a text"
            ),
            (
                1703,
                json!({"characters": 501, "limit": 500}),
                "a decision has at most 500 characters, and this one has 501"
            ),
        ]
        .map(|(code, data, text)| (code, data, text.to_owned()))
    );
}

#[test]
fn the_errors_of_the_methods_that_change_a_decision_say_what_holds_instead() {
    let number = Number::new(4);
    let settled = |status, by: Option<u32>| RejectError::Settled {
        number,
        status,
        by: by.map(Number::new),
    };
    let unknown = AcceptError::UnknownDecision {
        project: "app".to_owned(),
        number,
    };
    let replaced = SupersedeError::Replaced {
        number,
        replaces: Number::new(1),
        by: Number::new(3),
    };

    let errors = [
        encoded(&unknown),
        encoded(&settled(Status::Rejected, None)),
        encoded(&settled(Status::Superseded, Some(5))),
        encoded(&replaced),
    ];

    assert_eq!(
        errors,
        [
            (
                1704,
                json!({"project": "app", "number": "D-4"}),
                "no decision D-4 in project app"
            ),
            (
                1705,
                json!({"number": "D-4", "status": "rejected", "by": null}),
                "decision D-4 is rejected already"
            ),
            (
                1705,
                json!({"number": "D-4", "status": "superseded", "by": "D-5"}),
                "decision D-4 is superseded already, by D-5"
            ),
            (
                1706,
                json!({"number": "D-4", "replaces": "D-1", "by": "D-3"}),
                "decision D-4 would replace D-1, which D-3 has replaced already; \
                 reject D-4, or supersede D-3"
            ),
        ]
        .map(|(code, data, text)| (code, data, text.to_owned()))
    );
}
