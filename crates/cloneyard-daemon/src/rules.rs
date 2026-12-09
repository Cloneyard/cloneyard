use std::fmt::Write as _;

use cloneyard_api::rules::{Briefing, Layer, LayerError, LayerKind, ShowParams};
use cloneyard_store::Rules;

use crate::node::Node;

/// The tokens a briefing should keep to; a longer one still reaches its clones whole.
pub(crate) const BUDGET: u64 = 2_000;

const PREAMBLE: &str = "# Rules\n\n\
    Cloneyard gives you these rules on top of the repo's own instructions. \
    Where two of them disagree, the later section wins.\n";

pub(crate) async fn show(
    node: &Node,
    params: ShowParams,
) -> anyhow::Result<Result<Briefing, LayerError>> {
    let ShowParams { project, repo } = params;
    Ok(node.store.rules(project, repo).await?.map(briefing))
}

/// The briefing of the layers in `rules`, with the size of each.
pub(crate) fn briefing(rules: Vec<Rules>) -> Briefing {
    let text = compile(&rules);
    let layers = rules
        .into_iter()
        .map(|Rules { kind, name, text }| Layer {
            kind,
            name,
            tokens: tokens(&text),
            text,
        })
        .collect();
    Briefing {
        tokens: tokens(&text),
        text,
        layers,
        budget: BUDGET,
    }
}

/// The rules of the layers that have any, from the first to the last, each under a heading that names it, after a heading of their own and a line on what they are; empty when no layer has rules.
pub(crate) fn compile(rules: &[Rules]) -> String {
    let mut text = String::new();
    for layer in rules {
        let rules = tidy(&layer.text);
        if rules.is_empty() {
            continue;
        }
        if text.is_empty() {
            text.push_str(PREAMBLE);
        }
        let name = layer.name.as_deref().unwrap_or_default();
        let heading = match layer.kind {
            LayerKind::Profile => "Profile".to_owned(),
            LayerKind::Project => format!("Project {name}"),
            LayerKind::Repo => format!("Repo {name}"),
        };
        let _ = write!(text, "\n## {heading}\n\n{rules}");
    }
    text
}

/// `text` without the blank lines at its start and its end, with a line break after its last line; empty when it has nothing but whitespace.
pub(crate) fn tidy(text: &str) -> String {
    let (Some(first), Some(last)) = (
        text.find(|c: char| !c.is_whitespace()),
        text.rfind(|c: char| !c.is_whitespace()),
    ) else {
        return String::new();
    };
    let start = text[..first].rfind('\n').map_or(0, |at| at + 1);
    let end = text[last..].find('\n').map_or(text.len(), |at| last + at);
    format!("{}\n", &text[start..end])
}

/// The size of `text` in tokens, as its bytes divided by 4, rounded up.
pub(crate) fn tokens(text: &str) -> u64 {
    u64::try_from(text.len().div_ceil(4)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use cloneyard_api::rules::{Briefing, LayerKind, Show, ShowParams};
    use cloneyard_rpc::{ClientError, Error};
    use cloneyard_store::Rules;
    use tempfile::TempDir;

    use super::{BUDGET, compile, tidy, tokens};
    use crate::router::tests::{TestClient, connect, new_repo, open_node};

    fn rules(kind: LayerKind, name: Option<&str>, text: &str) -> Rules {
        Rules {
            kind,
            name: name.map(str::to_owned),
            text: text.to_owned(),
        }
    }

    fn params(project: Option<&str>, repo: Option<&str>) -> ShowParams {
        ShowParams {
            project: project.map(str::to_owned),
            repo: repo.map(str::to_owned),
        }
    }

    async fn client(dir: &TempDir) -> TestClient {
        let node = open_node(dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("web", "/code/web")))
            .await
            .unwrap()
            .unwrap();
        connect(node)
    }

    #[test]
    fn compiles_the_layers_in_order_each_under_its_heading() {
        let text = compile(&[
            rules(LayerKind::Profile, None, "Answer in Polish."),
            rules(
                LayerKind::Project,
                Some("app"),
                "The API contract between the repos is `docs/api.md` in the backend.\n",
            ),
            rules(LayerKind::Repo, Some("web"), "Tests: `npm test`.\n"),
        ]);

        assert_eq!(
            text,
            "# Rules\n\
             \n\
             Cloneyard gives you these rules on top of the repo's own instructions. \
             Where two of them disagree, the later section wins.\n\
             \n\
             ## Profile\n\
             \n\
             Answer in Polish.\n\
             \n\
             ## Project app\n\
             \n\
             The API contract between the repos is `docs/api.md` in the backend.\n\
             \n\
             ## Repo web\n\
             \n\
             Tests: `npm test`.\n"
        );
        assert_eq!(tokens(&text), 71);
    }

    #[test]
    fn leaves_out_a_layer_without_rules_or_with_blank_ones() {
        let text = compile(&[
            rules(LayerKind::Profile, None, ""),
            rules(LayerKind::Project, Some("app"), " \n\t\n"),
            rules(LayerKind::Repo, Some("web"), "Tests: `npm test`."),
        ]);

        assert!(!text.contains("## Profile"), "{text}");
        assert!(!text.contains("## Project"), "{text}");
        assert!(
            text.ends_with("\n## Repo web\n\nTests: `npm test`.\n"),
            "{text}"
        );
    }

    #[test]
    fn compiles_no_layers_with_rules_to_an_empty_text() {
        assert_eq!(compile(&[]), "");
        assert_eq!(compile(&[rules(LayerKind::Profile, None, "\n\n")]), "");
    }

    #[test]
    fn keeps_the_headings_of_the_rules_themselves() {
        let text = compile(&[rules(
            LayerKind::Project,
            Some("app"),
            "# Style\n\n## Rust\n\nNo `unwrap` outside tests.\n",
        )]);

        assert!(
            text.ends_with(
                "\n## Project app\n\n# Style\n\n## Rust\n\nNo `unwrap` outside tests.\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn tidies_away_the_blank_lines_around_the_text_and_nothing_else() {
        assert_eq!(
            tidy("\n  \n  - one\n\n  - two  \n\n\t\n"),
            "  - one\n\n  - two  \n"
        );
        assert_eq!(tidy("one\r\ntwo\r\n\r\n"), "one\r\ntwo\r\n");
        assert_eq!(tidy(" \n\t"), "");
    }

    #[test]
    fn counts_a_token_per_four_bytes_rounded_up() {
        assert_eq!(
            ["", "a", "abcd", "abcde", "żółw"].map(tokens),
            [0, 1, 1, 2, 2]
        );
    }

    #[tokio::test]
    async fn shows_the_layers_asked_for_with_their_size_and_the_budget() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let profile = client.request::<Show>(params(None, None)).await.unwrap();
        let project = client
            .request::<Show>(params(Some("app"), None))
            .await
            .unwrap();
        let repo = client
            .request::<Show>(params(Some("app"), Some("web")))
            .await
            .unwrap();

        let kinds = |briefing: &Briefing| -> Vec<(LayerKind, Option<String>, u64)> {
            briefing
                .layers
                .iter()
                .map(|layer| (layer.kind, layer.name.clone(), layer.tokens))
                .collect()
        };
        assert_eq!(kinds(&profile), [(LayerKind::Profile, None, 0)]);
        assert_eq!(
            kinds(&project),
            [
                (LayerKind::Profile, None, 0),
                (LayerKind::Project, Some("app".to_owned()), 0),
            ]
        );
        assert_eq!(
            kinds(&repo),
            [
                (LayerKind::Profile, None, 0),
                (LayerKind::Project, Some("app".to_owned()), 0),
                (LayerKind::Repo, Some("web".to_owned()), 0),
            ]
        );
        assert_eq!(
            (repo.text.as_str(), repo.tokens, repo.budget),
            ("", 0, BUDGET)
        );
    }

    #[tokio::test]
    async fn names_the_project_or_the_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let project = client.request::<Show>(params(Some("crm"), None)).await;
        let repo = client
            .request::<Show>(params(Some("app"), Some("api")))
            .await;

        let messages = [project, repo].map(|result| match result {
            Err(ClientError::Method(error)) => error.to_string(),
            other => panic!("expected an error of rules.show, got {other:?}"),
        });
        assert_eq!(messages, ["no project crm", "no repo api in project app"]);
    }

    #[tokio::test]
    async fn refuses_a_repo_without_its_project_as_invalid() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let result = client.request::<Show>(params(None, Some("web"))).await;

        match result {
            Err(ClientError::Rpc(error)) => assert_eq!(
                (error.code, error.data),
                (
                    Error::INVALID_PARAMS,
                    Some("a repo needs its project".into())
                )
            ),
            other => panic!("expected invalid params, got {other:?}"),
        }
    }
}
