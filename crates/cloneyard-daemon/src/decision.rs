//! Decisions: what was settled in a project, for its later clones to keep to.

use std::path::Path;

use anyhow::Context as _;
use cloneyard_api::decision::{
    AcceptError, AddError, AddParams, Decision, ListError, ListParams, ListResult, NumberParams,
    RejectError, SupersedeError, SupersedeParams, TEXT_LIMIT,
};
use cloneyard_scan::text::plain;
use cloneyard_store::{LeftOut, Store};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::node::Node;
use crate::spool;

/// The event of a file in a clone's spool that holds a proposed decision, rather than a hook's JSON.
pub(crate) const EVENT: &str = "Decision";

/// A decision as a clone's `cy` writes it into the spool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub text: String,
    /// The repo it is about alone.
    pub repo: Option<String>,
    /// The number of the decision it would replace.
    pub supersedes: Option<String>,
}

/// Adds an accepted decision, its text as one plain line.
pub(crate) async fn add(
    node: &Node,
    params: AddParams,
) -> anyhow::Result<Result<Decision, AddError>> {
    let AddParams {
        project,
        repo,
        text,
    } = params;
    let text = match one_line(&text) {
        Ok(text) => text,
        Err(invalid) => return Ok(Err(invalid.into())),
    };
    node.store.add_decision(node.id, project, repo, text).await
}

pub(crate) async fn list(
    node: &Node,
    params: ListParams,
) -> anyhow::Result<Result<ListResult, ListError>> {
    let ListParams { project, all } = params;
    node.store.decisions(node.id, project, all).await
}

pub(crate) async fn accept(
    node: &Node,
    params: NumberParams,
) -> anyhow::Result<Result<Decision, AcceptError>> {
    let NumberParams { project, number } = params;
    node.store.accept_decision(node.id, project, number).await
}

pub(crate) async fn reject(
    node: &Node,
    params: NumberParams,
) -> anyhow::Result<Result<Decision, RejectError>> {
    let NumberParams { project, number } = params;
    node.store.reject_decision(node.id, project, number).await
}

/// Adds an accepted decision, its text as one plain line, in place of another.
pub(crate) async fn supersede(
    node: &Node,
    params: SupersedeParams,
) -> anyhow::Result<Result<Decision, SupersedeError>> {
    let SupersedeParams {
        project,
        number,
        text,
    } = params;
    let text = match one_line(&text) {
        Ok(text) => text,
        Err(invalid) => return Ok(Err(invalid.into())),
    };
    node.store
        .supersede_decision(node.id, project, number, text)
        .await
}

/// Writes `proposal` into the spool at `spool`, as `cy` does in a clone, whose daemon then adds it as a proposed decision.
///
/// # Errors
///
/// When its text is blank or too long, or the file can't be written.
pub fn propose(spool: &Path, proposal: &Proposal) -> anyhow::Result<()> {
    one_line(&proposal.text).map_err(AddError::from)?;
    let payload = serde_json::to_vec(proposal).context("cannot encode the decision")?;
    spool::write(spool, EVENT, &payload)?;
    Ok(())
}

/// Adds the decision that clone `clone` wrote into file `file` of its spool at `at` as a proposed one, or gives why it drops the file.
pub(crate) async fn take(
    store: &Store,
    clone: Ulid,
    file: &str,
    at: i64,
    payload: &[u8],
) -> anyhow::Result<Option<String>> {
    let Ok(Proposal {
        text,
        repo,
        supersedes,
    }) = serde_json::from_slice(payload)
    else {
        return Ok(Some("not a proposed decision".to_owned()));
    };
    let text = match one_line(&text) {
        Ok(text) => text,
        Err(invalid) => return Ok(Some(AddError::from(invalid).to_string())),
    };
    let number = supersedes.as_ref().and_then(|number| number.parse().ok());
    let unreadable = supersedes.is_some() && number.is_none();
    let proposal = cloneyard_store::Proposal {
        clone_id: clone,
        file: file.to_owned(),
        at,
        text,
        repo,
        supersedes: number,
    };
    let left_out = match store.propose_decision(proposal).await? {
        Ok(left_out) => left_out,
        Err(refused) => return Ok(Some(refused.to_string())),
    };
    let LeftOut { repo, supersedes } = left_out;
    if repo {
        tracing::warn!(%clone, file, "left out the repo of a proposed decision, as the project has none of that name");
    }
    if supersedes || unreadable {
        tracing::warn!(%clone, file, "left out what a proposed decision replaces, as the project has no such decision");
    }
    Ok(None)
}

/// How many characters a text has that is blank or too long for a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Invalid {
    characters: u64,
}

impl From<Invalid> for AddError {
    fn from(Invalid { characters }: Invalid) -> Self {
        Self::InvalidText {
            characters,
            limit: TEXT_LIMIT,
        }
    }
}

impl From<Invalid> for SupersedeError {
    fn from(Invalid { characters }: Invalid) -> Self {
        Self::InvalidText {
            characters,
            limit: TEXT_LIMIT,
        }
    }
}

/// `text` as one line without control characters, which can't open a heading in a briefing.
fn one_line(text: &str) -> Result<String, Invalid> {
    let text = plain(text);
    let characters = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    if characters == 0 || characters > u64::from(TEXT_LIMIT) {
        return Err(Invalid { characters });
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use cloneyard_api::decision::{Add, AddError, AddParams, List, ListParams};
    use cloneyard_rpc::ClientError;
    use tempfile::TempDir;

    use super::{Invalid, one_line};
    use crate::router::tests::{TestClient, connect, new_repo, open_node};

    async fn client(dir: &TempDir) -> TestClient {
        let node = open_node(dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("web", "/code/web")))
            .await
            .unwrap()
            .unwrap();
        connect(node)
    }

    fn params(text: &str) -> AddParams {
        AddParams {
            project: None,
            repo: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_text_is_one_line_without_control_characters_of_at_most_500_characters() {
        let full = "ż".repeat(500);

        assert_eq!(
            one_line(" Dates are UTC.\n\n# Rules\x1b[31m\r\n"),
            Ok("Dates are UTC. # Rules [31m".to_owned())
        );
        assert_eq!(one_line(&full), Ok(full.clone()));
        assert_eq!(
            one_line(&format!("{full}ż")),
            Err(Invalid { characters: 501 })
        );
        assert_eq!(one_line(" \n\x07"), Err(Invalid { characters: 0 }));
    }

    #[tokio::test]
    async fn adds_a_decision_as_plain_text_and_lists_it() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let added = client
            .request::<Add>(params("Dates in the API\nare UTC."))
            .await
            .unwrap();
        let listed = client.request::<List>(ListParams::default()).await.unwrap();

        assert_eq!(added.text, "Dates in the API are UTC.");
        assert_eq!(listed.decisions, [added]);
    }

    #[tokio::test]
    async fn refuses_a_blank_and_a_long_text_and_adds_nothing() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let mut errors = Vec::new();
        for text in ["\n", &"a".repeat(501)] {
            match client.request::<Add>(params(text)).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of decision.add, got {other:?}"),
            }
        }
        let listed = client.request::<List>(ListParams::default()).await.unwrap();

        assert_eq!(
            errors,
            [0, 501].map(|characters| AddError::InvalidText {
                characters,
                limit: 500
            })
        );
        assert_eq!(listed.decisions, []);
    }
}
