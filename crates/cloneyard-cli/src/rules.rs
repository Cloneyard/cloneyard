use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitStatus;

use anyhow::{Context as _, bail};
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};

use cloneyard_api::layer::LayerKind;
use cloneyard_api::rules::{Briefing, Layer, Set, SetParams, Show, ShowParams};
use cloneyard_daemon::paths;
use cloneyard_daemon::work::WorkDir;

use crate::connection;
use crate::output::{self, grouped, table};

/// Prints the briefing of the layers asked for, then the size of the repo's commands, of the section on its scan, of each layer with rules, of the whole and of the decisions and the handoff on top of it, with a warning on stderr when the briefing is over its budget.
pub(crate) fn show(project: Option<String>, repo: Option<String>) -> anyhow::Result<()> {
    let params = ShowParams { project, repo };
    let briefing =
        connection::with_client(async |client| Ok(client.request::<Show>(params).await?))?;
    if briefing.text.is_empty() {
        output::line("no rules")?;
        return Ok(());
    }
    output::line(&briefing.text)?;
    for line in sizes(&briefing) {
        output::line(line)?;
    }
    warn_over_budget(&briefing);
    Ok(())
}

/// Opens the rules of a layer in `$VISUAL`, `$EDITOR` or `vi`, and saves them when the editor changed them and ended without an error.
pub(crate) fn edit(project: Option<String>, repo: Option<String>) -> anyhow::Result<()> {
    let params = ShowParams {
        project: project.clone(),
        repo: repo.clone(),
    };
    let shown = connection::with_client(async |client| Ok(client.request::<Show>(params).await?))?;
    let before = edited(&shown)?.text.clone();
    // An editor puts files of its own next to the one it edits.
    let dir = WorkDir::create(&paths::data_dir()?, "rules-")?;
    let path = &dir.path().join("rules.md");
    fs::write(path, &before).with_context(|| format!("cannot write {}", path.display()))?;
    let editor = editor();
    let status = run_editor(&editor, path)?;
    if !status.success() {
        bail!("{editor} ended with {status}, so the rules are not saved");
    }
    let after =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    if after == before {
        output::line("rules unchanged")?;
        return Ok(());
    }
    let whose = match (&project, &repo) {
        (None, _) => "your profile".to_owned(),
        (Some(project), None) => format!("project {project}"),
        (Some(project), Some(repo)) => format!("repo {repo} in project {project}"),
    };
    let params = SetParams {
        project,
        repo,
        text: after,
    };
    let saved = connection::with_client(async |client| Ok(client.request::<Set>(params).await?))?;
    output::line(format_args!(
        "saved the rules of {whose} ({} tokens)",
        grouped(edited(&saved)?.tokens)
    ))?;
    warn_over_budget(&saved);
    Ok(())
}

/// Runs `editor` on the file at `path` through `sh`.
fn run_editor(editor: &str, path: &Path) -> anyhow::Result<ExitStatus> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    runtime.block_on(async {
        // Ctrl+C reaches the editor as well; with a handler in place, cy outlives it and removes the file.
        let _interrupt = signal(SignalKind::interrupt()).context("cannot handle SIGINT")?;
        Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(path)
            .status()
            .await
            .with_context(|| format!("cannot run {editor}"))
    })
}

/// The layer that `cy rules edit` edits: the last one, of the repo, the project or the profile.
fn edited(briefing: &Briefing) -> anyhow::Result<&Layer> {
    briefing
        .layers
        .last()
        .context("the daemon gave a briefing without layers")
}

/// `$VISUAL`, or `$EDITOR`, or `vi`, as a command for `sh`.
fn editor() -> String {
    ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|variable| env::var(variable).ok())
        .find(|editor| !editor.trim().is_empty())
        .unwrap_or_else(|| "vi".to_owned())
}

/// A line for the repo's commands and one for the section on its scan when there are any, one for each layer with rules, one for the briefing against its budget and one each for the decisions and the handoff, which don't count against it, when there are any.
fn sizes(briefing: &Briefing) -> Vec<String> {
    let row = |label: &str, tokens: u64| vec![label.to_owned(), grouped(tokens)];
    let section = |label: &str, tokens: u64| (tokens > 0).then(|| row(label, tokens));
    let layers = briefing
        .layers
        .iter()
        .filter(|layer| !layer.text.trim().is_empty())
        .map(|layer| {
            let name = layer.name.as_deref().unwrap_or_default();
            let label = match layer.kind {
                LayerKind::Profile => "profile".to_owned(),
                LayerKind::Project => format!("project {name}"),
                LayerKind::Repo => format!("repo {name}"),
            };
            row(&label, layer.tokens)
        });
    let mut rows: Vec<Vec<String>> = section("commands", briefing.commands)
        .into_iter()
        .chain(section("scan", briefing.scan))
        .chain(layers)
        .collect();
    let whole = rows.len();
    rows.push(row("briefing", briefing.tokens));
    rows.extend(section("decisions", briefing.decisions));
    rows.extend(section("handoff", briefing.handoff));
    table(&rows, 1..2)
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            if row == whole {
                format!("{line} of {} tokens", grouped(briefing.budget))
            } else {
                format!("{line} tokens")
            }
        })
        .collect()
}

/// Warns on stderr when the briefing is over its budget, as clones still get all of it.
pub(crate) fn warn_over_budget(briefing: &Briefing) {
    if briefing.tokens > briefing.budget {
        output::note(format_args!(
            "warning: the briefing has {} tokens, over its budget of {}; clones still get all of it",
            grouped(briefing.tokens),
            grouped(briefing.budget)
        ));
    }
}

#[cfg(test)]
mod tests {
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::rules::{Briefing, Layer};

    use super::sizes;

    fn layer(kind: LayerKind, name: Option<&str>, text: &str, tokens: u64) -> Layer {
        Layer {
            kind,
            name: name.map(str::to_owned),
            text: text.to_owned(),
            tokens,
        }
    }

    #[test]
    fn sizes_name_the_commands_the_scan_each_layer_with_rules_the_whole_against_its_budget_the_decisions_and_the_handoff()
     {
        let briefing = Briefing {
            text: "# Commands\n".to_owned(),
            commands: 24,
            scan: 47,
            decisions: 164,
            handoff: 312,
            layers: vec![
                layer(LayerKind::Profile, None, "Answer in Polish.\n", 5),
                layer(LayerKind::Project, Some("app"), "", 0),
                layer(LayerKind::Repo, Some("web"), "Tests: `npm test`.\n", 1_234),
            ],
            tokens: 1_310,
            budget: 2_000,
        };
        let of_a_scan = Briefing {
            commands: 0,
            decisions: 0,
            handoff: 0,
            layers: Vec::new(),
            ..briefing.clone()
        };

        assert_eq!(
            sizes(&briefing),
            [
                "commands      24 tokens",
                "scan          47 tokens",
                "profile        5 tokens",
                "repo web   1,234 tokens",
                "briefing   1,310 of 2,000 tokens",
                "decisions    164 tokens",
                "handoff      312 tokens",
            ]
        );
        assert_eq!(
            sizes(&of_a_scan),
            ["scan         47 tokens", "briefing  1,310 of 2,000 tokens"]
        );
    }
}
