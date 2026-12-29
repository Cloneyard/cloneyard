//! Decisions: what was settled in a project, for its later clones to keep to.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_api::decision::{
    AcceptError, AddError, AddParams, Decision, ListError, ListParams, ListResult, Number,
    NumberParams, RejectError, SupersedeError, SupersedeParams, TEXT_LIMIT,
};
use cloneyard_scan::text::{self, plain};
use cloneyard_store::{LeftOut, Store};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::node::Node;
use crate::rules::{replace, tokens};
use crate::{paths, spool};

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

/// The decisions that hold in a project, for a clone of one of its repos.
pub(crate) struct Decided {
    project: String,
    repo: String,
    /// Whether the project has other repos, which a decision can be about.
    several_repos: bool,
    /// By number.
    holding: Vec<Decision>,
    /// Where the clone reads all of them.
    file: PathBuf,
}

impl Decided {
    pub(crate) async fn of(node: &Node, project: &str, repo: &str) -> anyhow::Result<Self> {
        let projects = node.store.projects(node.id).await?;
        let found = projects
            .into_iter()
            .find(|found| found.name == project)
            .with_context(|| format!("no project {project}"))?;
        let listed = node
            .store
            .decisions(node.id, Some(project.to_owned()), false)
            .await??;
        Ok(Self {
            project: found.name,
            repo: repo.to_owned(),
            several_repos: found.repos.len() > 1,
            holding: listed.decisions,
            file: paths::decisions(&node.data_dir, found.id),
        })
    }

    /// The project's own decisions and those about the clone's repo.
    pub(crate) fn own(&self) -> Vec<&Decision> {
        self.holding
            .iter()
            .filter(|decision| decision.repo.as_ref().is_none_or(|repo| *repo == self.repo))
            .collect()
    }

    /// The newest of `own` whose section fits in `limit` tokens, or none when not even one does.
    pub(crate) fn fitting(&self, limit: u64) -> Vec<&Decision> {
        let mut listed = self.own();
        while !listed.is_empty() && tokens(&self.section(&listed)) > limit {
            listed.remove(0);
        }
        listed
    }

    /// The section of the briefing with the decisions `listed`, the file with the rest when there are any and how the clone proposes one; ADR 0025 has the measurements behind its sentences.
    pub(crate) fn section(&self, listed: &[&Decision]) -> String {
        let mut text = "# Decisions\n\n".to_owned();
        if !listed.is_empty() {
            let _ = writeln!(
                text,
                "These were decided in project {} and still hold. \
                 Keep to them instead of settling them again.\n",
                self.project
            );
            for Decision {
                number,
                text: decided,
                ..
            } in listed
            {
                let _ = writeln!(text, "- {number}: {decided}");
            }
            text.push('\n');
        }
        let own = self.own().len();
        let older = own - listed.len();
        let elsewhere = self.holding.len() > own;
        if older > 0 || elsewhere {
            let file = self.file.display();
            if listed.is_empty() {
                let _ = writeln!(
                    text,
                    "Project {} has decisions that still hold only in {file}, one JSON object a line. \
                     Read it before you change code or say how this project does something.\n",
                    self.project
                );
            } else {
                let rest = match (older, elsewhere) {
                    (0, _) => "the decisions about this project's other repos are".to_owned(),
                    (1, false) => "1 older one is".to_owned(),
                    (1, true) => {
                        "1 older one and the decisions about this project's other repos are"
                            .to_owned()
                    }
                    (_, false) => format!("{older} older ones are"),
                    (_, true) => format!(
                        "{older} older ones and the decisions about this project's other repos are"
                    ),
                };
                let _ = writeln!(
                    text,
                    "This list isn't all of them: {rest} only in {file}, one JSON object a line. \
                     Read it before you change code or say how this project does something, \
                     unless this list covers it.\n"
                );
            }
        }
        text.push_str(
            "When your user says how something is to be done from now on, not only in this task, \
             such as a format, a convention or one of two ways to do a thing, \
             run `cy decision add \"<one sentence that stands on its own>\"`, as a command by itself, \
             before you end your turn, so that later clones keep to it. ",
        );
        if self.several_repos {
            let _ = write!(
                text,
                "Add `--repo {}` when it is about this repo alone. ",
                self.repo
            );
        }
        if !listed.is_empty() {
            text.push_str(
                "When it changes a decision above, \
                 run `cy decision supersede <D-n> \"<the new one>\"` instead. ",
            );
        }
        text.push_str(
            "It holds once your user accepts it. \
             Don't record what only this task needs or what you chose yourself.\n",
        );
        text
    }

    /// Writes all of them to the file, also when there are none, for `clone` and the clones of the project that already run, and gives it.
    pub(crate) fn write(self, clone: Ulid) -> anyhow::Result<PathBuf> {
        let mut text = String::new();
        for decision in &self.holding {
            let line = Line {
                id: decision.number,
                decision: &decision.text,
                repo: decision.repo.as_deref(),
                date: text::date(decision.at),
                by: decision
                    .clone
                    .map_or_else(|| "user".to_owned(), |clone| clone.to_string()),
            };
            text.push_str(&serde_json::to_string(&line).context("cannot encode a decision")?);
            text.push('\n');
        }
        replace(&self.file, clone, &text)?;
        Ok(self.file)
    }
}

/// A decision in the file that clones read.
#[derive(Serialize)]
struct Line<'a> {
    id: Number,
    decision: &'a str,
    repo: Option<&'a str>,
    date: String,
    /// The handle of the clone that proposed it, or `user`.
    by: String,
}

/// How many characters a text has that is blank or too long for a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Invalid {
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

/// `text` as one line without control characters, which can't open a heading in a briefing, unless it is blank or too long.
pub(crate) fn one_line(text: &str) -> Result<String, Invalid> {
    let text = plain(text);
    let characters = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    if characters == 0 || characters > u64::from(TEXT_LIMIT) {
        return Err(Invalid { characters });
    }
    Ok(text)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use cloneyard_api::clone::Handle;
    use cloneyard_api::decision::{
        Add, AddError, AddParams, Decision, List, ListParams, Number, Status,
    };
    use cloneyard_rpc::ClientError;
    use tempfile::TempDir;

    use ulid::Ulid;

    use super::{Decided, Invalid, one_line};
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

    /// Decision `number`, about `repo` alone when one is given.
    pub(crate) fn decision(number: u32, repo: Option<&str>) -> Decision {
        Decision {
            id: Ulid::nil(),
            number: Number::new(number),
            project: "app".to_owned(),
            repo: repo.map(str::to_owned),
            text: format!("Thing {number} is settled."),
            said: None,
            status: Status::Accepted,
            clone: None,
            session: None,
            at: 1_793_872_800_000,
            supersedes: None,
            superseded_by: None,
        }
    }

    /// What was decided in project `app`, which has other repos when a decision is about one, for a clone of its repo `web`.
    pub(crate) fn decided_with(holding: Vec<Decision>) -> Decided {
        Decided {
            project: "app".to_owned(),
            repo: "web".to_owned(),
            several_repos: holding.iter().any(|decision| decision.repo.is_some()),
            holding,
            file: PathBuf::from("/data/decisions.jsonl"),
        }
    }

    fn section(decided: &Decided, limit: u64) -> String {
        decided.section(&decided.fitting(limit))
    }

    const PROPOSE: &str = "When your user says how something is to be done from now on, \
        not only in this task, such as a format, a convention or one of two ways to do a thing, \
        run `cy decision add \"<one sentence that stands on its own>\"`, as a command by itself, \
        before you end your turn, so that later clones keep to it. ";
    const REPO: &str = "Add `--repo web` when it is about this repo alone. ";
    const SUPERSEDE: &str = "When it changes a decision above, \
        run `cy decision supersede <D-n> \"<the new one>\"` instead. ";
    const HOLDS: &str = "It holds once your user accepts it. \
        Don't record what only this task needs or what you chose yourself.\n";
    const DECIDED: &str = "These were decided in project app and still hold. \
        Keep to them instead of settling them again.\n";

    #[test]
    fn the_section_without_a_decision_says_only_how_to_propose_one() {
        let none = decided_with(Vec::new());

        assert_eq!(
            section(&none, 1_000),
            format!("# Decisions\n\n{PROPOSE}{HOLDS}")
        );
    }

    #[test]
    fn the_section_lists_the_decisions_of_the_project_and_the_repo_and_names_the_file_with_the_rest()
     {
        let one_repo = decided_with(vec![decision(1, None), decision(3, None)]);
        let several = decided_with(vec![
            decision(1, None),
            decision(2, Some("api")),
            decision(3, Some("web")),
        ]);

        let list = "\n- D-1: Thing 1 is settled.\n- D-3: Thing 3 is settled.\n\n";
        assert_eq!(
            section(&one_repo, 1_000),
            format!("# Decisions\n\n{DECIDED}{list}{PROPOSE}{SUPERSEDE}{HOLDS}")
        );
        assert_eq!(
            section(&several, 1_000),
            format!(
                "# Decisions\n\n{DECIDED}{list}\
                 This list isn't all of them: the decisions about this project's other repos are only in /data/decisions.jsonl, \
                 one JSON object a line. \
                 Read it before you change code or say how this project does something, \
                 unless this list covers it.\n\n\
                 {PROPOSE}{REPO}{SUPERSEDE}{HOLDS}"
            )
        );
    }

    #[test]
    fn a_section_over_its_limit_loses_its_oldest_decisions_and_says_how_many() {
        let with = |about: Option<&str>| {
            let long = Decision {
                text: "a".repeat(400),
                ..decision(1, None)
            };
            let mut holding = vec![long, decision(2, None), decision(3, None)];
            holding.extend(about.map(|repo| decision(4, Some(repo))));
            decided_with(holding)
        };
        let rest = |decided: &Decided, limit: u64| {
            let section = section(decided, limit);
            assert!(super::tokens(&section) <= limit, "{section}");
            let listed = section.matches("\n- D-").count();
            let (_, rest) = section.split_once("isn't all of them: ").unwrap();
            (listed, rest.split_once(" only in").unwrap().0.to_owned())
        };
        let (alone, elsewhere) = (with(None), with(Some("api")));
        let size = |decided: &Decided, listed: usize| {
            let own = decided.own();
            super::tokens(&decided.section(&own[own.len() - listed..]))
        };

        let cut = [(&alone, 2), (&alone, 1), (&elsewhere, 2), (&elsewhere, 1)]
            .map(|(decided, listed)| rest(decided, size(decided, listed)));

        assert_eq!(
            cut,
            [
                (2, "1 older one is"),
                (1, "2 older ones are"),
                (
                    2,
                    "1 older one and the decisions about this project's other repos are"
                ),
                (
                    1,
                    "2 older ones and the decisions about this project's other repos are"
                ),
            ]
            .map(|(listed, rest)| (listed, rest.to_owned()))
        );
    }

    #[test]
    fn a_section_that_lists_none_of_the_decisions_only_names_their_file() {
        let elsewhere = decided_with(vec![decision(1, Some("api"))]);

        assert_eq!(
            section(&elsewhere, 1_000),
            format!(
                "# Decisions\n\n\
                 Project app has decisions that still hold only in /data/decisions.jsonl, \
                 one JSON object a line. \
                 Read it before you change code or say how this project does something.\n\n\
                 {PROPOSE}{REPO}{HOLDS}"
            )
        );
    }

    #[test]
    fn the_file_has_a_line_for_each_decision_and_is_there_also_without_one() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("decisions/01K/decisions.jsonl");
        let of_a_clone = Decision {
            clone: Some(Handle::new(7)),
            ..decision(2, Some("api"))
        };
        let write = |holding| {
            let decided = Decided {
                file: file.clone(),
                ..decided_with(holding)
            };
            assert_eq!(decided.write(Ulid::nil()).unwrap(), file);
            fs::read_to_string(&file).unwrap()
        };

        let two = write(vec![decision(1, None), of_a_clone]);
        let none = write(Vec::new());

        assert_eq!(
            two,
            "{\"id\":\"D-1\",\"decision\":\"Thing 1 is settled.\",\"repo\":null,\"date\":\"2026-11-05\",\"by\":\"user\"}\n\
             {\"id\":\"D-2\",\"decision\":\"Thing 2 is settled.\",\"repo\":\"api\",\"date\":\"2026-11-05\",\"by\":\"CT-0007\"}\n"
        );
        assert_eq!(none, "");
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
