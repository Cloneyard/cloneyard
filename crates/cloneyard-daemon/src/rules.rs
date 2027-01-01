use std::fmt::{self, Write as _};
use std::fs::{self, DirBuilder, File};
use std::io::Write as _;
use std::iter;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_api::clone::{Clone, Handle};
use cloneyard_api::handoff::{Handoff, Item, State};
use cloneyard_api::layer::LayerKind;
use cloneyard_api::project::Repo;
use cloneyard_api::property::{Key, Property};
use cloneyard_api::repo::ScanResult;
use cloneyard_api::rules::{Briefing, Layer, LayerError, SetParams, ShowParams};
use cloneyard_scan::text;
use cloneyard_store::{HandoffsOf, LeftHandoff, Rules};
use ulid::Ulid;

use crate::decision::Decided;
use crate::node::Node;
use crate::{paths, property};

/// The tokens a briefing should keep to; a longer one still reaches its clones whole.
pub(crate) const BUDGET: u64 = 2_000;

/// The most tokens the decisions and the handoff take together, on top of that budget; over it each loses its oldest items.
const SHARED_LIMIT: u64 = 1_000;

/// What each of the two has for sure, and what the other leaves it comes on top.
const SHARE: u64 = SHARED_LIMIT / 2;

const PREAMBLE: &str = "# Rules\n\n\
    Cloneyard gives you these rules on top of the repo's own instructions. \
    Where two of them disagree, the later section wins.\n";

pub(crate) async fn show(
    node: &Node,
    params: ShowParams,
) -> anyhow::Result<Result<Briefing, LayerError>> {
    let ShowParams { project, repo } = params;
    let rules = match node.store.rules(project.clone(), repo.clone()).await? {
        Ok(rules) => rules,
        Err(error) => return Ok(Err(error)),
    };
    Ok(Ok(briefing_of(node, project, repo, rules).await?))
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
    let rules = match node
        .store
        .set_rules(project.clone(), repo.clone(), tidy(&text))
        .await?
    {
        Ok(rules) => rules,
        Err(error) => return Ok(Err(error)),
    };
    Ok(Ok(briefing_of(node, project, repo, rules).await?))
}

/// The briefing of `rules`, with the commands, the scan, the decisions and the last handoff of repo `repo` in project `project` when both are named.
async fn briefing_of(
    node: &Node,
    project: Option<String>,
    repo: Option<String>,
    rules: Vec<Rules>,
) -> anyhow::Result<Briefing> {
    let (Some(project), Some(repo)) = (project, repo) else {
        return Ok(briefing(None, None, rules, None, None));
    };
    let found = repo_of(node, &project, &repo).await?;
    let (scanned, left) = match found {
        Some(found) => {
            let of = HandoffsOf::Repo(found.id);
            let left = node.store.last_handoff(of, &[State::Written]).await?;
            (Scanned::of(node, found).await?, left)
        }
        None => (None, None),
    };
    let left = left.map(|handoff| Left {
        repo: repo.clone(),
        handoff,
    });
    let properties = property::of_repo(node, &project, &repo).await?;
    let decided = Decided::of(node, &project, &repo).await?;
    let commands = Commands::of(repo, &properties);
    Ok(briefing(
        Some(&commands),
        scanned.as_ref(),
        rules,
        Some(&decided),
        left.as_ref(),
    ))
}

/// Repo `repo` of project `project`, when it is on this node.
pub(crate) async fn repo_of(
    node: &Node,
    project: &str,
    repo: &str,
) -> anyhow::Result<Option<Repo>> {
    let projects = node.store.projects(node.id).await?;
    Ok(projects
        .into_iter()
        .find(|found| found.name == project)
        .and_then(|found| found.repos.into_iter().find(|found| found.name == repo)))
}

/// The files a clone reads at its start, outside its directory.
pub(crate) struct Written {
    pub(crate) briefing: PathBuf,
    /// The repo's last scan, in a directory of its own, when the briefing names it.
    pub(crate) scan: Option<PathBuf>,
    /// The decisions that hold in the project, in a directory of their own.
    pub(crate) decisions: PathBuf,
}

impl Written {
    /// What the sandbox shows: the directories of the scan and the decisions, as Landlock's rule on a file ends with the rename that replaces it.
    pub(crate) fn shown(&self) -> Vec<PathBuf> {
        let dirs = self
            .named()
            .into_iter()
            .filter_map(|file| file.parent().map(Path::to_owned));
        iter::once(self.briefing.clone()).chain(dirs).collect()
    }

    /// The files that the briefing names, which the clone reads with a tool.
    pub(crate) fn named(&self) -> Vec<PathBuf> {
        self.scan.iter().chain([&self.decisions]).cloned().collect()
    }
}

/// Writes the briefing of `clone`, from its repo's commands, its last scan and the rules and decisions of its project and repo as they are now and the handoff the clone started from, to its file, and the scan and the decisions to the files the briefing names; warns when the briefing is over its budget.
pub(crate) async fn write_briefing(node: &Node, clone: &Clone) -> anyhow::Result<Written> {
    let rules = node
        .store
        .rules(Some(clone.project.clone()), Some(clone.repo.clone()))
        .await??;
    let scanned = match repo_of(node, &clone.project, &clone.repo).await? {
        Some(repo) => Scanned::of(node, repo).await?,
        None => None,
    };
    let left = node.store.starting_handoff(clone.id).await?;
    let left = left.map(|handoff| Left {
        repo: clone.repo.clone(),
        handoff,
    });
    let properties = property::of_repo(node, &clone.project, &clone.repo).await?;
    let commands = Commands::of(clone.repo.clone(), &properties);
    let decided = Decided::of(node, &clone.project, &clone.repo).await?;
    let briefing = briefing(
        Some(&commands),
        scanned.as_ref(),
        rules,
        Some(&decided),
        left.as_ref(),
    );
    if briefing.tokens > briefing.budget {
        tracing::warn!(
            handle = %clone.handle,
            tokens = briefing.tokens,
            budget = briefing.budget,
            "the briefing is over its budget, and the clone gets all of it"
        );
    }
    let file = paths::briefing(&node.data_dir, clone.id);
    write_private(&file, &briefing.text)?;
    if let Some(scanned) = &scanned {
        scanned.write(clone.id)?;
    }
    Ok(Written {
        briefing: file,
        scan: scanned.map(|scanned| scanned.file),
        decisions: decided.write(clone.id)?,
    })
}

/// Writes `text` to `file`, which only the daemon's user can read, as its directory.
fn write_private(file: &Path, text: &str) -> anyhow::Result<()> {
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
        .open(file)
        .and_then(|mut opened| opened.write_all(text.as_bytes()))
        .with_context(|| format!("cannot write {}", file.display()))
}

/// Puts `text` in place of what `file` holds, through a file of `clone`'s own, as another clone may be writing it too.
pub(crate) fn replace(file: &Path, clone: Ulid, text: &str) -> anyhow::Result<()> {
    let temporary = file.with_extension(format!("{clone}.tmp"));
    write_private(&temporary, text)?;
    fs::rename(&temporary, file)
        .with_context(|| format!("cannot move {} to {}", temporary.display(), file.display()))
}

/// The last scan of a repo, which read a commit, and the file its clones read it from.
pub(crate) struct Scanned {
    repo: String,
    /// The repo's top level, which heads the text of a scan kept without a remote.
    path: String,
    scan: ScanResult,
    file: PathBuf,
}

impl Scanned {
    /// The last scan of `repo`, unless it has none or the scan read no commit.
    async fn of(node: &Node, repo: Repo) -> anyhow::Result<Option<Self>> {
        let Some(scan) = node.store.last_scan(&repo).await? else {
            return Ok(None);
        };
        if scan.head.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            file: paths::scan(&node.data_dir, repo.id),
            repo: repo.name,
            path: repo.path,
            scan,
        }))
    }

    /// The section of the briefing that names the file.
    fn section(&self) -> String {
        let head = self.scan.head.as_deref().unwrap_or_default();
        format!(
            "# Scan\n\n\
             Cloneyard scanned repo {} at commit {} on {}. \
             Read {} for its stack, commands, CI, lines of code, licence, history, docs and agent files.\n",
            self.repo,
            &head[..head.len().min(7)],
            text::date(self.scan.at),
            self.file.display()
        )
    }

    /// Writes the scan, as `cy repo scan` prints it, to its file.
    fn write(&self, clone: Ulid) -> anyhow::Result<()> {
        replace(&self.file, clone, &text::render(&self.path, &self.scan))
    }
}

/// The commands of a repo that its properties, its project's or the profile's set.
pub(crate) struct Commands {
    repo: String,
    /// In the order of `Key::ALL`.
    set: Vec<(Key, String)>,
}

impl Commands {
    pub(crate) fn of(repo: String, properties: &[Property]) -> Self {
        let set = [Key::Install, Key::Test, Key::Lint, Key::Build]
            .into_iter()
            .filter_map(|key| Some((key, property::text(properties, key)?.to_owned())))
            .collect();
        Self { repo, set }
    }

    /// The section of the briefing that names the commands, or empty when none is set.
    fn section(&self) -> String {
        if self.set.is_empty() {
            return String::new();
        }
        let mut text = format!(
            "# Commands\n\nCloneyard has these commands for repo {}:\n\n",
            self.repo
        );
        for (key, command) in &self.set {
            let _ = writeln!(text, "- {key}: {command}");
        }
        text
    }
}

/// What a briefing has before its handoff.
#[derive(Debug, Clone, Copy)]
struct Above {
    rules: bool,
    decisions: bool,
}

/// What an earlier clone left, for the clones of a repo.
pub(crate) struct Left {
    /// The name of that repo, which can be another one than the earlier clone's.
    repo: String,
    handoff: LeftHandoff,
}

impl Left {
    /// The section of the briefing with the handoff, after what is `above` it and wins over it, or empty when it has no item; ADR 0024 has the measurements behind its sentences. It loses its oldest items, first what is done, until it fits in `limit` tokens.
    fn section(&self, above: Above, limit: u64) -> String {
        let Handoff {
            done,
            in_progress,
            next_steps,
            open_questions,
            ..
        } = &self.handoff.handoff;
        let done: Vec<Item> = done
            .iter()
            .map(|text| Item {
                text: text.clone(),
                from: None,
            })
            .collect();
        let mut lists = [
            ("Done", done.as_slice()),
            ("In progress", in_progress),
            ("Next steps", next_steps),
            ("Open questions", open_questions),
        ]
        .map(|(heading, items)| List {
            left: self,
            heading,
            items,
            left_out: 0,
        });
        if lists.iter().all(|list| list.items.is_empty()) {
            return String::new();
        }
        loop {
            let text = self.text(above, &lists);
            let oldest = lists.iter_mut().find(|list| !list.items.is_empty());
            match oldest {
                Some(list) if tokens(&text) > limit => {
                    list.items = &list.items[1..];
                    list.left_out += 1;
                }
                _ => return text,
            }
        }
    }

    fn text(&self, above: Above, lists: &[List<'_>]) -> String {
        let LeftHandoff {
            handoff,
            handle,
            repo,
            branch,
            ..
        } = &self.handoff;
        let own = &self.repo;
        let same_repo = repo == own;
        let place = if same_repo {
            "this repo".to_owned()
        } else {
            format!("repo {repo}")
        };
        let date = text::date(handoff.at);
        let what = if handoff.compacted {
            format!(
                "had in {place} when its session was compacted on {date}, and it may still be at work"
            )
        } else {
            format!("left in {place} when its session ended on {date}")
        };
        let mut text = format!(
            "# Handoff\n\n\
             This is what clone {handle} {what}. \
             It is background, not a task: start on none of it unless you are asked to. "
        );
        let winning: Vec<&str> = [(above.rules, "rules"), (above.decisions, "decisions")]
            .into_iter()
            .filter_map(|(there, name)| there.then_some(name))
            .collect();
        if !winning.is_empty() {
            let _ = write!(text, "The {} above win over it. ", winning.join(" and "));
        }
        let _ = if same_repo {
            write!(
                text,
                "Its changes were made in a checkout of its own that you can't reach. \
                 Yours may have them, in the same form or another, or lack them, so go by the code you find. \
                 If you are asked to go on with that work and the code it builds on is missing, \
                 say so and name its branch, `{branch}`, instead of writing it again."
            )
        } else {
            write!(
                text,
                "You are in repo {own} and can't reach the code of repo {repo}, \
                 so build on the names and formats given here. \
                 If you are asked to go on with that work, do the part that belongs in {own}."
            )
        };
        let items = lists.iter().flat_map(|list| list.items);
        let others: Vec<Handle> = items.filter_map(|item| item.from).collect();
        if !others.is_empty() {
            text.push_str(
                " An item with a handle after it was left by that clone, on its own branch.",
            );
        }
        let elsewhere = |other: &Handle| self.elsewhere(*other).is_some();
        if same_repo && others.iter().any(elsewhere) {
            let _ = write!(
                text,
                " You are in repo {own} and can't reach the code of the repo that an item names, \
                 so build on the names and formats given here. \
                 If you are asked to go on with such an item, do the part that belongs in {own}."
            );
        }
        if !same_repo && !others.iter().all(elsewhere) {
            text.push_str(
                " If the code it builds on is missing, \
                 say so and name that branch instead of writing it again.",
            );
        }
        text.push('\n');
        for list in lists {
            let _ = write!(text, "{list}");
        }
        text
    }

    /// The repo of clone `other`, when it isn't the one this handoff is for.
    fn elsewhere(&self, other: Handle) -> Option<&str> {
        let repo = self.handoff.repos.get(&other)?;
        (*repo != self.repo).then_some(repo)
    }
}

/// A list of the handoff in the briefing, without the oldest items that it had no room for.
struct List<'a> {
    left: &'a Left,
    heading: &'static str,
    items: &'a [Item],
    left_out: usize,
}

impl fmt::Display for List<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.items.is_empty() && self.left_out == 0 {
            return Ok(());
        }
        write!(f, "\n## {}\n\n", self.heading)?;
        match self.left_out {
            0 => {}
            1 => writeln!(f, "- 1 older item left out")?,
            left_out => writeln!(f, "- {left_out} older items left out")?,
        }
        for Item { text, from } in self.items {
            match from.map(|from| (from, self.left.elsewhere(from))) {
                Some((handle, Some(repo))) => writeln!(f, "- {text} ({handle} in {repo})")?,
                Some((handle, None)) => writeln!(f, "- {text} ({handle})")?,
                None => writeln!(f, "- {text}")?,
            }
        }
        Ok(())
    }
}

/// The briefing of `commands` and the repo's scan, when a repo is asked for, of the layers in `rules`, of what was `decided` and of what an earlier clone `left`, with the size of each.
pub(crate) fn briefing(
    commands: Option<&Commands>,
    scanned: Option<&Scanned>,
    rules: Vec<Rules>,
    decided: Option<&Decided>,
    left: Option<&Left>,
) -> Briefing {
    let commands = commands.map_or_default(Commands::section);
    let scan = scanned.map_or_default(Scanned::section);
    let text = compile(&[&commands, &scan], &rules);
    let with_rules = !compile_rules(&rules).is_empty();
    let (decisions, handoff) = shared(with_rules, decided, left);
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
        text: joined([text.as_str(), &decisions, &handoff]),
        commands: tokens(&commands),
        scan: tokens(&scan),
        decisions: tokens(&decisions),
        handoff: tokens(&handoff),
        layers,
        budget: BUDGET,
    }
}

/// The sections of the decisions and of the handoff, each with half of the tokens they share and what the other leaves of its own.
fn shared(rules: bool, decided: Option<&Decided>, left: Option<&Left>) -> (String, String) {
    let left_by = |used: u64| SHARE.max(SHARED_LIMIT.saturating_sub(used));
    let handoff = |decisions: bool, limit: u64| {
        left.map_or_default(|left| left.section(Above { rules, decisions }, limit))
    };
    let Some(decided) = decided else {
        return (String::new(), handoff(false, SHARED_LIMIT));
    };
    let whole = tokens(&handoff(!decided.own().is_empty(), u64::MAX));
    let listed = decided.fitting(left_by(whole));
    let decisions = decided.section(&listed);
    let handoff = handoff(!listed.is_empty(), left_by(tokens(&decisions)));
    (decisions, handoff)
}

/// The `sections` that aren't empty, then the rules of the layers that have any, from the first to the last, each under a heading that names it, after a heading of their own and a line on what they are; a blank line between each two, and empty when there are neither sections nor rules.
pub(crate) fn compile(sections: &[&str], rules: &[Rules]) -> String {
    let rules = compile_rules(rules);
    joined(sections.iter().copied().chain([rules.as_str()]))
}

/// The `parts` that aren't empty, with a blank line between each two.
fn joined<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n")
}

fn compile_rules(rules: &[Rules]) -> String {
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
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    use cloneyard_api::clone::Handle;
    use cloneyard_api::handoff::{Handoff, Item, State};
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::property::{self, Key, Property, Source, Value};
    use cloneyard_api::repo::{Capped, Ci, History, ScanResult};
    use cloneyard_api::rules::{Briefing, LayerError, Set, SetParams, Show, ShowParams};
    use cloneyard_rpc::{ClientError, Error};
    use cloneyard_store::{LeftHandoff, Rules};
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{Above, BUDGET, Commands, Left, Scanned, Written, briefing, compile, tidy, tokens};
    use crate::decision::tests::{decided_with, decision};
    use crate::paths;
    use crate::router::tests::{TestClient, connect, new_repo, open_node};

    /// The section on decisions for a project with one repo and no decision.
    const NO_DECISIONS: &str = "# Decisions\n\
        \n\
        When your user says how something is to be done from now on, not only in this task, \
        such as a format, a convention or one of two ways to do a thing, \
        run `cy decision add \"<one sentence that stands on its own>\"`, as a command by itself, \
        before you end your turn, so that later clones keep to it. \
        It holds once your user accepts it. \
        Don't record what only this task needs or what you chose yourself.\n";

    const NOTHING: Above = Above {
        rules: false,
        decisions: false,
    };
    const RULES: Above = Above {
        rules: true,
        ..NOTHING
    };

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
        let text = compile(
            &[],
            &[
                rules(LayerKind::Profile, None, "Answer in Polish."),
                rules(
                    LayerKind::Project,
                    Some("app"),
                    "The API contract between the repos is `docs/api.md` in the backend.\n",
                ),
                rules(LayerKind::Repo, Some("web"), "Tests: `npm test`.\n"),
            ],
        );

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

    /// The properties with `commands` set on repo `web`.
    fn with_commands(commands: &[(Key, &str)]) -> Vec<Property> {
        Key::ALL
            .into_iter()
            .map(|key| {
                let command = commands.iter().find(|(set, _)| *set == key);
                Property {
                    key,
                    value: command.map(|(_, command)| Value::Text((*command).to_owned())),
                    source: command.map(|_| Source {
                        kind: LayerKind::Repo,
                        name: Some("web".to_owned()),
                    }),
                }
            })
            .collect()
    }

    fn section(commands: &[(Key, &str)]) -> String {
        Commands::of("web".to_owned(), &with_commands(commands)).section()
    }

    #[test]
    fn puts_the_commands_that_are_set_in_a_section_before_the_rules() {
        let commands = section(&[(Key::Test, "cargo test"), (Key::Install, "npm ci")]);
        let rules = [rules(LayerKind::Profile, None, "Answer in Polish.")];

        let text = compile(&[&commands], &rules);

        assert_eq!(
            text,
            "# Commands\n\
             \n\
             Cloneyard has these commands for repo web:\n\
             \n\
             - install: npm ci\n\
             - test: cargo test\n\
             \n\
             # Rules\n\
             \n\
             Cloneyard gives you these rules on top of the repo's own instructions. \
             Where two of them disagree, the later section wins.\n\
             \n\
             ## Profile\n\
             \n\
             Answer in Polish.\n"
        );
        assert_eq!(text, format!("{commands}\n{}", compile(&[], &rules)));
        assert_eq!(tokens(&commands), 24);
    }

    /// A scan of commit `head` on 2026-11-05.
    fn scan(head: Option<&str>) -> ScanResult {
        ScanResult {
            at: 1_793_872_800_000,
            remote: None,
            head: head.map(str::to_owned),
            branch: Some("main".to_owned()),
            history: History::default(),
            stack: Capped::default(),
            commands: Capped::default(),
            ci: Ci::default(),
            code: Capped::default(),
            licence: None,
            docs: Capped::default(),
            agent_files: Vec::new(),
        }
    }

    fn scanned(file: PathBuf) -> Scanned {
        Scanned {
            repo: "web".to_owned(),
            path: "/code/web".to_owned(),
            scan: scan(Some("d207c66f0b8e4e6f8c1a2b3c4d5e6f708192a3b4")),
            file,
        }
    }

    #[test]
    fn puts_the_scan_between_the_commands_and_the_rules() {
        let scanned = scanned(PathBuf::from("/data/briefings/scans/01K/scan.txt"));
        let commands = Commands::of("web".to_owned(), &with_commands(&[(Key::Test, "npm test")]));
        let profile = vec![rules(LayerKind::Profile, None, "Answer in Polish.")];

        let briefing = briefing(Some(&commands), Some(&scanned), profile.clone(), None, None);

        let section = "# Scan\n\
                       \n\
                       Cloneyard scanned repo web at commit d207c66 on 2026-11-05. \
                       Read /data/briefings/scans/01K/scan.txt for its stack, commands, CI, \
                       lines of code, licence, history, docs and agent files.\n";
        assert_eq!(scanned.section(), section);
        assert_eq!(
            briefing.text,
            format!(
                "{}\n{section}\n{}",
                commands.section(),
                compile(&[], &profile)
            )
        );
        assert_eq!(
            (briefing.commands, briefing.scan),
            (tokens(&commands.section()), tokens(section))
        );
        assert_eq!(briefing.scan, 48);
    }

    /// The handoff that clone CT-0002 of repo `web` left on 2026-11-05, after CT-0001 in the same repo, for a clone of repo `repo`.
    fn left_for(repo: &str) -> Left {
        Left {
            repo: repo.to_owned(),
            handoff: LeftHandoff {
                handoff: Handoff {
                    id: Ulid::nil(),
                    session: "2f6c".to_owned(),
                    at: 1_793_872_800_000,
                    compacted: false,
                    state: State::Written,
                    reason: None,
                    cost_usd_micros: Some(1_400),
                    done: vec!["Added the export.".to_owned()],
                    in_progress: Vec::new(),
                    next_steps: vec![item("Make JSON the default.", None)],
                    open_questions: Vec::new(),
                },
                handle: Handle::new(2),
                repo: "web".to_owned(),
                branch: "cloneyard/ct-0002".to_owned(),
                repos: BTreeMap::from([(Handle::new(1), "web".to_owned())]),
            },
        }
    }

    fn item(text: &str, from: Option<u32>) -> Item {
        Item {
            text: text.to_owned(),
            from: from.map(Handle::new),
        }
    }

    #[test]
    fn puts_the_handoff_after_the_rules_outside_the_budget() {
        let profile = vec![rules(LayerKind::Profile, None, "Answer in Polish.")];

        let briefing = briefing(None, None, profile.clone(), None, Some(&left_for("web")));

        let section = "# Handoff\n\
             \n\
             This is what clone CT-0002 left in this repo when its session ended on 2026-11-05. \
             It is background, not a task: start on none of it unless you are asked to. \
             The rules above win over it. \
             Its changes were made in a checkout of its own that you can't reach. \
             Yours may have them, in the same form or another, or lack them, so go by the code you find. \
             If you are asked to go on with that work and the code it builds on is missing, \
             say so and name its branch, `cloneyard/ct-0002`, instead of writing it again.\n\
             \n\
             ## Done\n\
             \n\
             - Added the export.\n\
             \n\
             ## Next steps\n\
             \n\
             - Make JSON the default.\n";
        let rules = compile(&[], &profile);
        assert_eq!(briefing.text, format!("{rules}\n{section}"));
        assert_eq!(
            (briefing.tokens, briefing.handoff),
            (tokens(&rules), tokens(section))
        );
    }

    #[test]
    fn a_handoff_from_another_repo_has_the_clone_do_the_part_of_its_own_repo() {
        let section = left_for("api").section(RULES, 1_000);

        assert_eq!(
            section,
            "# Handoff\n\
             \n\
             This is what clone CT-0002 left in repo web when its session ended on 2026-11-05. \
             It is background, not a task: start on none of it unless you are asked to. \
             The rules above win over it. \
             You are in repo api and can't reach the code of repo web, \
             so build on the names and formats given here. \
             If you are asked to go on with that work, do the part that belongs in api.\n\
             \n\
             ## Done\n\
             \n\
             - Added the export.\n\
             \n\
             ## Next steps\n\
             \n\
             - Make JSON the default.\n"
        );
    }

    #[test]
    fn the_handoff_says_when_its_clone_may_still_work_when_it_comes_from_another_repo_and_whose_its_items_are()
     {
        let mut left = left_for("api");
        left.handoff.handoff.compacted = true;
        left.handoff.handoff.open_questions = vec![item("Do the amounts stay strings?", Some(1))];

        let section = left.section(NOTHING, 1_000);

        assert!(
            section.starts_with(
                "# Handoff\n\
                 \n\
                 This is what clone CT-0002 had in repo web when its session was compacted on 2026-11-05, \
                 and it may still be at work. \
                 It is background, not a task: start on none of it unless you are asked to. \
                 You are in repo api "
            ),
            "{section}"
        );
        assert!(
            section.contains(
                "do the part that belongs in api. \
                 An item with a handle after it was left by that clone, on its own branch.\n\
                 \n\
                 ## Done\n"
            ),
            "{section}"
        );
        assert!(
            section.ends_with(
                "- Make JSON the default.\n\
                 \n\
                 ## Open questions\n\
                 \n\
                 - Do the amounts stay strings? (CT-0001 in web)\n"
            ),
            "{section}"
        );
    }

    /// What the handoff of CT-0002 in `web` says of an item that CT-0001 left in repo `of`, to a clone of repo `repo`, and that item.
    fn said_of_an_item(repo: &str, of: &str) -> (String, String) {
        let mut left = left_for(repo);
        left.handoff.repos = BTreeMap::from([(Handle::new(1), of.to_owned())]);
        left.handoff.handoff.next_steps = vec![item("Show the total.", Some(1))];
        let section = left.section(NOTHING, 1_000);
        let (_, said) = section
            .split_once(
                " An item with a handle after it was left by that clone, on its own branch.",
            )
            .unwrap();
        let (said, items) = said.split_once("\n\n## Done\n").unwrap();
        let (_, item) = items.split_once("## Next steps\n\n").unwrap();
        (said.to_owned(), item.to_owned())
    }

    #[test]
    fn an_item_left_in_another_repo_names_it_and_has_the_clone_do_the_part_of_its_own_repo() {
        assert_eq!(
            said_of_an_item("web", "api"),
            (
                " You are in repo web and can't reach the code of the repo that an item names, \
                 so build on the names and formats given here. \
                 If you are asked to go on with such an item, do the part that belongs in web."
                    .to_owned(),
                "- Show the total. (CT-0001 in api)\n".to_owned()
            )
        );
        assert_eq!(
            said_of_an_item("web", "web"),
            (String::new(), "- Show the total. (CT-0001)\n".to_owned())
        );
    }

    #[test]
    fn an_item_that_comes_back_to_its_own_repo_is_not_written_again_when_its_code_is_missing() {
        assert_eq!(
            said_of_an_item("api", "api"),
            (
                " If the code it builds on is missing, \
                 say so and name that branch instead of writing it again."
                    .to_owned(),
                "- Show the total. (CT-0001)\n".to_owned()
            )
        );
    }

    #[test]
    fn a_handoff_over_its_limit_loses_its_oldest_items_what_is_done_first() {
        let mut left = left_for("web");
        let handoff = &mut left.handoff.handoff;
        handoff.done = (1..=30).map(|n| format!("Did step {n}.")).collect();
        handoff.next_steps = vec![item("Do step 31.", Some(1)), item("Do step 32.", None)];
        let sizes = [1_000, 185, 169, 0].map(|limit| (limit, left.section(RULES, limit)));

        let lists = sizes.each_ref().map(|(_, section)| {
            let lists = section.split_once("\n## ").unwrap().1;
            lists.lines().collect::<Vec<_>>().join("|")
        });

        assert!(lists[0].starts_with("Done||- Did step 1.|"), "{}", lists[0]);
        assert_eq!(
            lists[1..],
            [
                "Done||- 26 older items left out|- Did step 27.|- Did step 28.|- Did step 29.|- Did step 30.||## Next steps||- Do step 31. (CT-0001)|- Do step 32.",
                "Done||- 30 older items left out||## Next steps||- 1 older item left out|- Do step 32.",
                "Done||- 30 older items left out||## Next steps||- 2 older items left out",
            ]
        );
        for (limit, section) in &sizes[..3] {
            assert!(tokens(section) <= *limit, "{section}");
        }
    }

    #[test]
    fn the_handoff_names_what_above_wins_over_it() {
        let left = left_for("web");

        let said = [(true, true), (true, false), (false, true), (false, false)].map(
            |(rules, decisions)| {
                let section = left.section(Above { rules, decisions }, 1_000);
                let (_, after) = section.split_once("unless you are asked to. ").unwrap();
                let (said, _) = after.split_once("Its changes were made").unwrap();
                said.to_owned()
            },
        );

        assert_eq!(
            said,
            [
                "The rules and decisions above win over it. ",
                "The rules above win over it. ",
                "The decisions above win over it. ",
                "",
            ]
        );
    }

    /// The sizes in tokens of the sections with as many decisions as `decided` and a handoff with `done` items.
    fn sizes(decided: u32, done: u32) -> (u64, u64) {
        let decided = decided_with((1..=decided).map(|number| decision(number, None)).collect());
        let mut left = left_for("web");
        left.handoff.handoff.done = (1..=done).map(|n| format!("Did step {n}.")).collect();
        let briefing = briefing(None, None, Vec::new(), Some(&decided), Some(&left));
        (briefing.decisions, briefing.handoff)
    }

    #[test]
    fn decisions_and_handoff_have_half_of_their_tokens_each_and_what_the_other_leaves() {
        let both = sizes(200, 200);
        let short_handoff = sizes(200, 1);
        let few_decisions = sizes(1, 200);
        let alone = decided_with((1..=200).map(|number| decision(number, None)).collect());
        let alone = briefing(None, None, Vec::new(), Some(&alone), None).decisions;

        let at_most = |size: u64, limit: u64| size <= limit && size + 12 > limit;
        assert!(
            at_most(both.0, 500) && at_most(both.0 + both.1, 1_000),
            "{both:?}"
        );
        assert!(
            at_most(short_handoff.0 + short_handoff.1, 1_000),
            "{short_handoff:?}"
        );
        assert!(
            at_most(few_decisions.0 + few_decisions.1, 1_000),
            "{few_decisions:?}"
        );
        assert!(at_most(alone, 1_000), "{alone}");
    }

    #[test]
    fn a_handoff_without_an_item_has_no_section() {
        let mut left = left_for("web");
        left.handoff.handoff.done.clear();
        left.handoff.handoff.next_steps.clear();

        let briefing = briefing(None, None, Vec::new(), None, Some(&left));

        assert_eq!((briefing.text.as_str(), briefing.handoff), ("", 0));
    }

    #[test]
    fn shows_the_directories_of_its_own_scan_and_decisions_and_names_their_files() {
        let scan = PathBuf::from("/data/briefings/scans/01K/scan.txt");
        let decisions = PathBuf::from("/data/briefings/decisions/01P/decisions.jsonl");
        let written = Written {
            briefing: PathBuf::from("/data/briefings/01C.md"),
            scan: Some(scan.clone()),
            decisions: decisions.clone(),
        };

        assert_eq!(
            written.shown(),
            [
                "/data/briefings/01C.md",
                "/data/briefings/scans/01K",
                "/data/briefings/decisions/01P",
            ]
            .map(PathBuf::from)
        );
        assert_eq!(written.named(), [scan, decisions]);
    }

    #[test]
    fn writes_the_scan_as_text_that_only_the_daemon_reads_in_place_of_the_last() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("briefings/scans/01K/scan.txt");
        let mut scanned = scanned(file.clone());
        scanned.write(Ulid::nil()).unwrap();
        scanned.scan.branch = None;

        scanned.write(Ulid::nil()).unwrap();

        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            cloneyard_scan::text::render("/code/web", &scanned.scan)
        );
        let mode =
            |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&dir.path().join("briefings")), 0o700);
        assert_eq!(
            fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1,
            "the temporary file stays"
        );
    }

    #[test]
    fn compiles_commands_without_rules_to_the_commands_alone_and_no_commands_to_the_rules_alone() {
        let commands = section(&[(Key::Build, "cargo build")]);
        let rules = [rules(LayerKind::Repo, Some("web"), "Tests: `npm test`.")];

        assert_eq!(
            compile(&[&commands], &[]),
            "# Commands\n\nCloneyard has these commands for repo web:\n\n- build: cargo build\n"
        );
        assert_eq!(section(&[]), "");
        assert_eq!(compile(&[&section(&[])], &rules), compile(&[], &rules));
    }

    #[test]
    fn leaves_out_a_layer_without_rules_or_with_blank_ones() {
        let text = compile(
            &[],
            &[
                rules(LayerKind::Profile, None, ""),
                rules(LayerKind::Project, Some("app"), " \n\t\n"),
                rules(LayerKind::Repo, Some("web"), "Tests: `npm test`."),
            ],
        );

        assert!(!text.contains("## Profile"), "{text}");
        assert!(!text.contains("## Project"), "{text}");
        assert!(
            text.ends_with("\n## Repo web\n\nTests: `npm test`.\n"),
            "{text}"
        );
    }

    #[test]
    fn compiles_no_layers_with_rules_to_an_empty_text() {
        assert_eq!(compile(&[], &[]), "");
        assert_eq!(
            compile(&[""], &[rules(LayerKind::Profile, None, "\n\n")]),
            ""
        );
    }

    #[test]
    fn keeps_the_headings_of_the_rules_themselves() {
        let text = compile(
            &[],
            &[rules(
                LayerKind::Project,
                Some("app"),
                "# Style\n\n## Rust\n\nNo `unwrap` outside tests.\n",
            )],
        );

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
            (repo.text.as_str(), repo.tokens, repo.decisions, repo.budget),
            (NO_DECISIONS, 0, 103, BUDGET)
        );
    }

    #[tokio::test]
    async fn shows_for_a_repo_the_file_of_its_last_scan_and_nothing_for_a_scan_without_a_commit() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        for (project, repo, path) in [("app", "web", "/code/web"), ("new", "new", "/code/new")] {
            node.store
                .add_project(node.id, project, Some(new_repo(repo, path)))
                .await
                .unwrap()
                .unwrap();
        }
        let commit = "d207c66f0b8e4e6f8c1a2b3c4d5e6f708192a3b4";
        for (path, head) in [("/code/web", Some(commit)), ("/code/new", None)] {
            node.store
                .keep_scan(node.id, path, None, scan(head))
                .await
                .unwrap();
        }
        let web = node.store.projects(node.id).await.unwrap()[0].repos[0].id;
        let file = paths::scan(&node.data_dir, web);
        let mut client = connect(node);

        let scanned = client
            .request::<Show>(params(Some("app"), Some("web")))
            .await
            .unwrap();
        let unborn = client
            .request::<Show>(params(Some("new"), Some("new")))
            .await
            .unwrap();
        let project = client
            .request::<Show>(params(Some("app"), None))
            .await
            .unwrap();

        assert_eq!(
            scanned.text,
            format!(
                "# Scan\n\
                 \n\
                 Cloneyard scanned repo web at commit d207c66 on 2026-11-05. \
                 Read {} for its stack, commands, CI, lines of code, licence, history, docs and agent files.\n\
                 \n{NO_DECISIONS}",
                file.display()
            )
        );
        assert_eq!(scanned.scan, scanned.tokens);
        assert!(!file.exists(), "showing the briefing wrote the scan");
        assert_eq!((unborn.text.as_str(), unborn.scan), (NO_DECISIONS, 0));
        assert_eq!((project.text.as_str(), project.scan), ("", 0));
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
            repo.text.ends_with(&format!(
                "\n## Repo web\n\nTests: `npm test`.\n\n{NO_DECISIONS}"
            )),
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
        assert_eq!(
            briefing.tokens,
            tokens(&briefing.text[..briefing.text.len() - NO_DECISIONS.len() - 1])
        );
        assert!(briefing.tokens > BUDGET, "{}", briefing.tokens);
        assert_eq!(briefing.budget, BUDGET);
        assert!(briefing.text.contains(long.trim_end()));
    }

    #[tokio::test]
    async fn shows_the_commands_of_a_repo_with_their_size_only_when_a_repo_is_asked_for() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        client
            .request::<property::Set>(property::SetParams {
                project: Some("app".to_owned()),
                repo: None,
                key: "test".to_owned(),
                value: Value::Text("npm test".to_owned()),
            })
            .await
            .unwrap();

        let project = client
            .request::<Show>(params(Some("app"), None))
            .await
            .unwrap();
        let repo = client
            .request::<Set>(set(Some("app"), Some("web"), "Answer in Polish."))
            .await
            .unwrap();

        assert_eq!((project.text.as_str(), project.commands), ("", 0));
        let commands = section(&[(Key::Test, "npm test")]);
        assert!(repo.text.starts_with(&commands), "{}", repo.text);
        assert!(
            repo.text.ends_with(&format!(
                "\n## Repo web\n\nAnswer in Polish.\n\n{NO_DECISIONS}"
            )),
            "{}",
            repo.text
        );
        assert_eq!(
            (repo.commands, repo.tokens),
            (
                tokens(&commands),
                tokens(&repo.text[..repo.text.len() - NO_DECISIONS.len() - 1])
            )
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
