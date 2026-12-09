use std::fmt::Write as _;
use std::fs::{DirBuilder, File};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::PathBuf;

use anyhow::Context as _;
use cloneyard_api::clone::Clone;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::rules::{Briefing, Layer, LayerError, SetParams, ShowParams};
use cloneyard_store::Rules;

use crate::node::Node;
use crate::paths;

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

/// Sets the rules of a layer, without the blank lines around them, and gives the briefing that `show` gives for the same project and repo.
pub(crate) async fn set(
    node: &Node,
    params: SetParams,
) -> anyhow::Result<Result<Briefing, LayerError>> {
    let SetParams {
        project,
        repo,
        text,
    } = params;
    Ok(node
        .store
        .set_rules(project, repo, tidy(&text))
        .await?
        .map(briefing))
}

/// Writes the briefing of `clone`, from the rules of its project and repo as they are now, to its file, also when it is empty, and gives the file; warns when it is over its budget.
pub(crate) async fn write_briefing(node: &Node, clone: &Clone) -> anyhow::Result<PathBuf> {
    let rules = node
        .store
        .rules(Some(clone.project.clone()), Some(clone.repo.clone()))
        .await??;
    let briefing = briefing(rules);
    if briefing.tokens > briefing.budget {
        tracing::warn!(
            handle = %clone.handle,
            tokens = briefing.tokens,
            budget = briefing.budget,
            "the briefing is over its budget, and the clone gets all of it"
        );
    }
    let file = paths::briefing(&node.data_dir, clone.id);
    if let Some(dir) = file.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
    }
    File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&file)
        .and_then(|mut opened| opened.write_all(briefing.text.as_bytes()))
        .with_context(|| format!("cannot write {}", file.display()))?;
    Ok(file)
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
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::rules::{Briefing, LayerError, Set, SetParams, Show, ShowParams};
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

    fn set(project: Option<&str>, repo: Option<&str>, text: &str) -> SetParams {
        SetParams {
            project: project.map(str::to_owned),
            repo: repo.map(str::to_owned),
            text: text.to_owned(),
        }
    }

    fn texts(briefing: &Briefing) -> Vec<&str> {
        briefing
            .layers
            .iter()
            .map(|layer| layer.text.as_str())
            .collect()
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
    async fn sets_the_rules_of_each_layer_and_gives_the_briefing_of_the_same_layers() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let profile = client
            .request::<Set>(set(None, None, "Answer in Polish."))
            .await
            .unwrap();
        let project = client
            .request::<Set>(set(Some("app"), None, "Read docs/api.md."))
            .await
            .unwrap();
        let repo = client
            .request::<Set>(set(Some("app"), Some("web"), "Tests: `npm test`."))
            .await
            .unwrap();

        assert_eq!(texts(&profile), ["Answer in Polish.\n"]);
        assert_eq!(
            texts(&project),
            ["Answer in Polish.\n", "Read docs/api.md.\n"]
        );
        assert_eq!(
            texts(&repo),
            [
                "Answer in Polish.\n",
                "Read docs/api.md.\n",
                "Tests: `npm test`.\n"
            ]
        );
        assert!(
            repo.text.ends_with("\n## Repo web\n\nTests: `npm test`.\n"),
            "{}",
            repo.text
        );
        assert_eq!(
            client
                .request::<Show>(params(Some("app"), Some("web")))
                .await
                .unwrap(),
            repo
        );
    }

    #[tokio::test]
    async fn keeps_the_rules_without_the_blank_lines_around_them_and_an_empty_text_as_none() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let set_once = client
            .request::<Set>(set(
                Some("app"),
                None,
                "\n \n- Answer in Polish.\n\n- Be brief.  \n\n",
            ))
            .await
            .unwrap();
        let emptied = client
            .request::<Set>(set(Some("app"), None, " \n"))
            .await
            .unwrap();

        assert_eq!(
            texts(&set_once)[1],
            "- Answer in Polish.\n\n- Be brief.  \n"
        );
        assert_eq!(texts(&emptied), ["", ""]);
        assert_eq!((emptied.text.as_str(), emptied.tokens), ("", 0));
    }

    #[tokio::test]
    async fn gives_the_size_of_each_layer_and_of_the_whole_over_the_budget_too() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        let long = "word ".repeat(1_700);

        let briefing = client
            .request::<Set>(set(Some("app"), Some("web"), &long))
            .await
            .unwrap();

        let sizes: Vec<u64> = briefing.layers.iter().map(|layer| layer.tokens).collect();
        assert_eq!(sizes, [0, 0, 2_126]);
        assert_eq!(briefing.tokens, tokens(&briefing.text));
        assert!(briefing.tokens > BUDGET, "{}", briefing.tokens);
        assert_eq!(briefing.budget, BUDGET);
        assert!(briefing.text.contains(long.trim_end()));
    }

    #[tokio::test]
    async fn names_the_project_or_the_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let shown = [
            client.request::<Show>(params(Some("crm"), None)).await,
            client
                .request::<Show>(params(Some("app"), Some("api")))
                .await,
        ];
        let set = [
            client
                .request::<Set>(set(Some("crm"), None, "Answer in Polish."))
                .await,
            client
                .request::<Set>(set(Some("app"), Some("api"), "Answer in Polish."))
                .await,
        ];

        let errors = |results: [Result<Briefing, ClientError<LayerError>>; 2]| {
            results.map(|result| match result {
                Err(ClientError::Method(error)) => error.to_string(),
                other => panic!("expected an error of a rules method, got {other:?}"),
            })
        };
        assert_eq!(
            errors(shown),
            ["no project crm", "no repo api in project app"]
        );
        assert_eq!(
            errors(set),
            ["no project crm", "no repo api in project app"]
        );
    }

    #[tokio::test]
    async fn refuses_a_repo_without_its_project_as_invalid() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let shown = client.request::<Show>(params(None, Some("web"))).await;
        let set = client
            .request::<Set>(set(None, Some("web"), "Answer in Polish."))
            .await;

        for result in [shown, set] {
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
}
