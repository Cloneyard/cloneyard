use cloneyard_api::rules::{Briefing, LayerKind, Show, ShowParams};

use crate::connection;
use crate::output::{grouped, table};

/// Prints the briefing of the layers asked for, then the size of each layer with rules and of the whole, with a warning on stderr when it is over its budget.
pub(crate) fn show(project: Option<String>, repo: Option<String>) -> anyhow::Result<()> {
    let params = ShowParams { project, repo };
    let briefing =
        connection::with_client(async |client| Ok(client.request::<Show>(params).await?))?;
    if briefing.text.is_empty() {
        println!("no rules");
        return Ok(());
    }
    println!("{}", briefing.text);
    for line in sizes(&briefing) {
        println!("{line}");
    }
    warn_over_budget(&briefing);
    Ok(())
}

/// A line for each layer with rules and one for the whole briefing against its budget.
fn sizes(briefing: &Briefing) -> Vec<String> {
    let mut rows: Vec<Vec<String>> = briefing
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
            vec![label, grouped(layer.tokens)]
        })
        .collect();
    rows.push(vec!["briefing".to_owned(), grouped(briefing.tokens)]);
    let last = rows.len() - 1;
    table(&rows, 1..2)
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            if row == last {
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
        eprintln!(
            "warning: the briefing has {} tokens, over its budget of {}; clones still get all of it",
            grouped(briefing.tokens),
            grouped(briefing.budget)
        );
    }
}

#[cfg(test)]
mod tests {
    use cloneyard_api::rules::{Briefing, Layer, LayerKind};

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
    fn sizes_name_each_layer_with_rules_and_the_whole_against_its_budget() {
        let briefing = Briefing {
            text: "# Rules\n".to_owned(),
            layers: vec![
                layer(LayerKind::Profile, None, "Answer in Polish.\n", 5),
                layer(LayerKind::Project, Some("app"), "", 0),
                layer(LayerKind::Repo, Some("web"), "Tests: `npm test`.\n", 1_234),
            ],
            tokens: 1_310,
            budget: 2_000,
        };

        assert_eq!(
            sizes(&briefing),
            [
                "profile       5 tokens",
                "repo web  1,234 tokens",
                "briefing  1,310 of 2,000 tokens",
            ]
        );
    }
}
