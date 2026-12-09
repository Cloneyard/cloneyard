use std::path::Path;

use cloneyard_api::repo::{Ci, Workflow};
use yaml_rust2::{Yaml, YamlLoader};

use crate::capped;
use crate::files::Files;

const WORKFLOWS: usize = 6;
const JOBS: usize = 6;
const RUNS: usize = 10;
const RUN_CHARS: usize = 80;

const WORKFLOW_DIRS: [&str; 3] = [
    ".github/workflows/",
    ".forgejo/workflows/",
    ".gitea/workflows/",
];

const OTHER: [&str; 6] = [
    ".gitlab-ci.yml",
    ".circleci/config.yml",
    "Jenkinsfile",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    ".travis.yml",
];

pub(crate) fn ci(files: &mut Files<'_>) -> anyhow::Result<Ci> {
    let paths: Vec<String> = files
        .paths()
        .into_iter()
        .filter(|path| {
            WORKFLOW_DIRS.iter().any(|dir| {
                path.strip_prefix(dir).is_some_and(|name| {
                    !name.contains('/')
                        && Path::new(name)
                            .extension()
                            .is_some_and(|extension| extension == "yml" || extension == "yaml")
                })
            })
        })
        .collect();
    let mut workflows = Vec::new();
    let mut runs: Vec<String> = Vec::new();
    for path in paths {
        let text = files.text(&path)?.unwrap_or_default();
        let (workflow, its_runs) = workflow(&path, &text);
        workflows.push(workflow);
        for run in its_runs {
            if !runs.contains(&run) {
                runs.push(run);
            }
        }
    }
    Ok(Ci {
        workflows: capped(workflows, WORKFLOWS),
        runs: capped(runs, RUNS),
        other: OTHER
            .into_iter()
            .filter(|path| files.has(path))
            .map(str::to_owned)
            .collect(),
    })
}

/// The workflow at `path` from its text, with the first line of each step's `run`.
pub(crate) fn workflow(path: &str, text: &str) -> (Workflow, Vec<String>) {
    let mut workflow = Workflow {
        path: path.to_owned(),
        name: None,
        events: Vec::new(),
        jobs: capped(Vec::new(), JOBS),
    };
    let Some(document) = YamlLoader::load_from_str(text)
        .ok()
        .and_then(|documents| documents.into_iter().next())
    else {
        return (workflow, Vec::new());
    };
    workflow.name = document["name"].as_str().map(str::to_owned);
    workflow.events = match &document["on"] {
        Yaml::String(event) => vec![event.clone()],
        Yaml::Array(events) => events.iter().filter_map(text_of).collect(),
        Yaml::Hash(events) => events.keys().filter_map(text_of).collect(),
        _ => Vec::new(),
    };
    let jobs = document["jobs"].as_hash();
    workflow.jobs = capped(
        jobs.into_iter()
            .flatten()
            .filter_map(|(id, _)| text_of(id))
            .collect(),
        JOBS,
    );
    let runs = jobs
        .into_iter()
        .flatten()
        .filter_map(|(_, job)| job["steps"].as_vec())
        .flatten()
        .filter_map(|step| step["run"].as_str())
        .filter_map(|run| run.lines().map(str::trim).find(|line| !line.is_empty()))
        .map(cut)
        .collect();
    (workflow, runs)
}

fn text_of(yaml: &Yaml) -> Option<String> {
    yaml.as_str().map(str::to_owned)
}

fn cut(line: &str) -> String {
    if line.chars().count() <= RUN_CHARS {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(RUN_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::{ci, workflow};
    use crate::files::tests::files;

    fn events(text: &str) -> Vec<String> {
        workflow(".github/workflows/ci.yml", text).0.events
    }

    #[test]
    fn on_may_be_one_event_a_list_or_a_map() {
        assert_eq!(
            [
                events("on: push\n"),
                events("on: [push, pull_request]\n"),
                events("on:\n  push:\n    branches: [main]\n  workflow_dispatch:\n"),
            ],
            [
                vec!["push".to_owned()],
                vec!["push".to_owned(), "pull_request".to_owned()],
                vec!["push".to_owned(), "workflow_dispatch".to_owned()],
            ]
        );
    }

    #[test]
    fn a_workflow_gives_its_name_its_jobs_and_the_first_line_of_each_run() {
        let text = "\
name: CI
on: push
jobs:
  test:
    steps:
      - uses: actions/checkout@v4
      - run: |

          cargo test --locked
          cargo test --doc
  lint:
    steps:
      - run: cargo clippy -- -D warnings
";

        let (workflow, runs) = workflow(".github/workflows/ci.yml", text);

        assert_eq!(workflow.name.as_deref(), Some("CI"));
        assert_eq!(workflow.jobs.items, ["test", "lint"]);
        assert_eq!(runs, ["cargo test --locked", "cargo clippy -- -D warnings"]);
    }

    #[test]
    fn a_workflow_that_does_not_parse_gives_its_path_only() {
        let (workflow, runs) = workflow(".github/workflows/ci.yml", "on: [push\njobs: {");

        assert_eq!(
            (workflow.name, workflow.events, workflow.jobs.items, runs),
            (None, Vec::new(), Vec::new(), Vec::new())
        );
    }

    #[test]
    fn a_long_run_is_cut_to_80_characters() {
        let text = format!(
            "jobs:\n  a:\n    steps:\n      - run: echo {}\n",
            "x".repeat(100)
        );

        let (_, runs) = workflow(".github/workflows/ci.yml", &text);

        assert_eq!(runs[0].chars().count(), 80);
        assert!(runs[0].ends_with("xx…"), "{}", runs[0]);
    }

    #[test]
    fn finds_the_workflows_of_each_forge_the_runs_once_and_names_other_ci_files() {
        let step = "jobs:\n  check:\n    steps:\n      - run: make test\n";
        let mut files = files(&[
            (".github/workflows/ci.yml", step),
            (".forgejo/workflows/release.yaml", step),
            (".github/workflows/README.md", ""),
            (".github/workflows/old/ci.yml", step),
            (".gitlab-ci.yml", ""),
            ("Jenkinsfile", ""),
        ]);

        let ci = ci(&mut files).unwrap();

        let paths: Vec<&str> = ci
            .workflows
            .items
            .iter()
            .map(|workflow| workflow.path.as_str())
            .collect();
        assert_eq!(
            paths,
            [
                ".forgejo/workflows/release.yaml",
                ".github/workflows/ci.yml"
            ]
        );
        assert_eq!(ci.runs.items, ["make test"]);
        assert_eq!(ci.other, [".gitlab-ci.yml", "Jenkinsfile"]);
    }
}
