use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use cloneyard_api::project::{self, Removed};
use cloneyard_api::repo;
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};
use ulid::Ulid;

use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

/// The ids of removed projects and repos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gone {
    pub projects: Vec<Ulid>,
    pub repos: Vec<Ulid>,
}

/// What a removal is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    Project,
    Repo,
}

/// Whether repo `id` is removed, as it is with its project.
pub(crate) fn repo_is_removed(changes: &Changes<'_>, id: &str) -> rusqlite::Result<bool> {
    changes.query_row(
        "SELECT removed_name IS NOT NULL FROM repo WHERE id = ?1",
        [id],
        |row| row.get(0),
    )
}

/// The ids of the rows that go with a project or a repo, apart from its own.
struct Belongings {
    /// The id and the name of each repo, by name.
    repos: Vec<(String, String)>,
    /// The ids with their numbers, a decision before the one it replaces.
    decisions: Vec<(String, i64)>,
    rules: Vec<String>,
    /// Whether one of `rules` has a text.
    written_rules: bool,
    properties: Vec<String>,
    scans: Vec<String>,
}

impl Store {
    /// Removes project `name` with its repos and what belongs to them, unless `dry_run` only tells what goes, or writes nothing when there is no such project or a clone of it isn't removed. Its row stays without its name, and the handoffs and searches that its clones have due are skipped.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid id.
    pub async fn remove_project(
        &self,
        name: &str,
        dry_run: bool,
    ) -> anyhow::Result<Result<(Removed, Gone), project::RemoveError>> {
        let context = format!("cannot remove project {name}");
        let name = name.to_owned();
        self.write(move |changes| {
            let Some(id) = project_id(changes, &name)? else {
                return Ok(Err(project::RemoveError::UnknownProject { name }));
            };
            let clones = clones(changes, Of::Project, &id)?;
            if !clones.is_empty() {
                return Ok(Err(project::RemoveError::HasClones { name, clones }));
            }
            let belongings = belongings(changes, Of::Project, &id)?;
            let removed = belongings.removed();
            if dry_run {
                return Ok(Ok((removed, Gone::default())));
            }
            let repos = belongings.delete(changes, Of::Project, &id)?;
            changes.update(
                Entity::Project,
                &[
                    ("id", json!(id)),
                    ("name", json!(id)),
                    ("removed_name", json!(name)),
                ],
            )?;
            let projects = vec![ulid(&id)?];
            Ok(Ok((removed, Gone { projects, repos })))
        })
        .await
        .context(context)
    }

    /// Removes repo `name` of project `project` and what belongs to it, as `remove_project` does; the project's next decision still gets a number that none had.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid id.
    pub async fn remove_repo(
        &self,
        project: &str,
        name: &str,
        dry_run: bool,
    ) -> anyhow::Result<Result<(Removed, Gone), repo::RemoveError>> {
        let context = format!("cannot remove repo {name} of project {project}");
        let (project, name) = (project.to_owned(), name.to_owned());
        self.write(move |changes| {
            let Some(project_id) = project_id(changes, &project)? else {
                return Ok(Err(repo::RemoveError::UnknownProject { name: project }));
            };
            let id: Option<String> = changes
                .query_row(
                    "SELECT id FROM repo \
                     WHERE project_id = ?1 AND name = ?2 AND removed_name IS NULL",
                    [&project_id, &name],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(id) = id else {
                return Ok(Err(repo::RemoveError::UnknownRepo { project, name }));
            };
            let clones = clones(changes, Of::Repo, &id)?;
            if !clones.is_empty() {
                return Ok(Err(repo::RemoveError::HasClones {
                    project,
                    name,
                    clones,
                }));
            }
            let belongings = belongings(changes, Of::Repo, &id)?;
            let removed = belongings.removed();
            if dry_run {
                return Ok(Ok((removed, Gone::default())));
            }
            let repos = belongings.delete(changes, Of::Repo, &id)?;
            let projects = Vec::new();
            Ok(Ok((removed, Gone { projects, repos })))
        })
        .await
        .context(context)
    }

    /// The projects and repos that are removed.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid id.
    pub async fn gone(&self) -> anyhow::Result<Gone> {
        self.call(|connection| {
            let ids = |table: &str| -> anyhow::Result<Vec<Ulid>> {
                let mut statement = connection.prepare(&format!(
                    "SELECT id FROM {table} WHERE removed_name IS NOT NULL ORDER BY id"
                ))?;
                let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
                ids.map(|id| ulid(&id?)).collect()
            };
            Ok(Gone {
                projects: ids("project")?,
                repos: ids("repo")?,
            })
        })
        .await
        .context("cannot list the removed projects and repos")
    }
}

impl Of {
    /// The column of a table that leads to it.
    fn column(self) -> &'static str {
        match self {
            Self::Project => "project_id",
            Self::Repo => "repo_id",
        }
    }

    /// The SQL of the ids of the repos that go with it, whose id is `?1`.
    fn repos(self) -> &'static str {
        match self {
            Self::Project => "SELECT id FROM repo WHERE project_id = ?1 AND removed_name IS NULL",
            Self::Repo => "SELECT id FROM repo WHERE id = ?1",
        }
    }
}

impl Belongings {
    fn removed(&self) -> Removed {
        Removed {
            repos: self.repos.iter().map(|(_, name)| name.clone()).collect(),
            rules: self.written_rules,
            properties: self.properties.len() as u64,
            decisions: self.decisions.len() as u64,
            scans: self.scans.len() as u64,
        }
    }

    /// Deletes them, skips the turns that clones of `of` with `id` have due, takes the repos' names, remotes and paths, and gives the ids of the repos.
    fn delete(self, changes: &mut Changes<'_>, of: Of, id: &str) -> anyhow::Result<Vec<Ulid>> {
        let last_decision = self.decisions.first().map(|(_, number)| *number);
        let decisions = self.decisions.into_iter().map(|(id, _)| id).collect();
        for (entity, ids) in [
            (Entity::Decision, decisions),
            (Entity::Rules, self.rules),
            (Entity::Property, self.properties),
            (Entity::RepoScan, self.scans),
        ] {
            for id in ids {
                changes.delete(entity, &[("id", json!(id))])?;
            }
        }
        for (entity, table) in [
            (Entity::Handoff, "handoff"),
            (Entity::DecisionSearch, "decision_search"),
        ] {
            let due: Vec<String> = changes.query_rows(
                &format!(
                    "SELECT id FROM {table} WHERE state IN ('due', 'failed') \
                     AND clone_id IN (SELECT id FROM clone WHERE {} = ?1) ORDER BY id",
                    of.column()
                ),
                [id],
                |row| row.get(0),
            )?;
            for id in due {
                changes.update(
                    entity,
                    &[
                        ("id", json!(id)),
                        ("state", json!("skipped")),
                        ("reason", Value::Null),
                    ],
                )?;
            }
        }
        let mut gone = Vec::new();
        for (id, name) in self.repos {
            let nodes: Vec<String> = changes.query_rows(
                "SELECT node_id FROM repo_path WHERE repo_id = ?1",
                [&id],
                |row| row.get(0),
            )?;
            for node in nodes {
                changes.delete(
                    Entity::RepoPath,
                    &[("repo_id", json!(id)), ("node_id", json!(node))],
                )?;
            }
            changes.update(
                Entity::Repo,
                &[
                    ("id", json!(id)),
                    ("name", json!(id)),
                    ("removed_name", json!(name)),
                    ("remote_url", Value::Null),
                    ("last_decision", json!(last_decision)),
                ],
            )?;
            gone.push(ulid(&id)?);
        }
        Ok(gone)
    }
}

/// The id of the project named `name`, if there is one.
fn project_id(changes: &Changes<'_>, name: &str) -> rusqlite::Result<Option<String>> {
    changes
        .query_row(
            "SELECT id FROM project WHERE name = ?1 AND removed_name IS NULL",
            [name],
            |row| row.get(0),
        )
        .optional()
}

/// The handles of the clones of `of` with `id` that aren't removed.
fn clones(changes: &Changes<'_>, of: Of, id: &str) -> rusqlite::Result<Vec<Handle>> {
    changes.query_rows(
        &format!(
            "SELECT handle FROM clone WHERE {} = ?1 AND removed_at IS NULL ORDER BY handle",
            of.column()
        ),
        [id],
        |row| row.get(0).map(Handle::new),
    )
}

/// What goes with `of` with `id`.
fn belongings(changes: &Changes<'_>, of: Of, id: &str) -> rusqlite::Result<Belongings> {
    let repos = of.repos();
    let own = format!("{} = ?1 OR repo_id IN ({repos})", of.column());
    let ids = |table: &str, condition: &str| {
        changes.query_rows(
            &format!("SELECT id FROM {table} WHERE {condition} ORDER BY id"),
            [id],
            |row| row.get(0),
        )
    };
    Ok(Belongings {
        repos: changes.query_rows(
            &format!("SELECT id, name FROM repo WHERE id IN ({repos}) ORDER BY name"),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?,
        decisions: changes.query_rows(
            &format!("SELECT id, number FROM decision WHERE {own} ORDER BY number DESC"),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?,
        rules: ids("rules", &own)?,
        written_rules: changes.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM rules WHERE ({own}) AND text <> '')"),
            [id],
            |row| row.get(0),
        )?,
        properties: ids("property", &own)?,
        scans: ids(
            "repo_scan",
            &format!(
                "repo_id IN ({repos}) \
                 OR remote_url IN (SELECT remote_url FROM repo WHERE id IN ({repos}))"
            ),
        )?,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{Clone, Handle, State, Usage};
    use cloneyard_api::decision::{Number, Status};
    use cloneyard_api::handoff;
    use cloneyard_api::project::{self, Removed};
    use cloneyard_api::property::{Key, Value};
    use cloneyard_api::repo;
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::Gone;
    use crate::clone::tests::{Fixture, add, new_clone};
    use crate::handoff::tests::{USED, record};
    use crate::scan::tests::scan;
    use crate::search::tests::found;
    use crate::store::tests::{change_log, open, sql};
    use crate::{HandoffEnd, HandoffsOf, NewRepo, SearchEnd, Store};

    const WEB: &str = "github.com/acme/web";

    /// Project `shop` with repos `api`, which has no remote, and `web`, and project `blog` with a repo of its own name; each of them has rules, a property, a decision and each repo a scan, and so has the profile its rules and property.
    pub(crate) struct Shop {
        pub(crate) store: Store,
        pub(crate) api: Fixture,
        pub(crate) web: Fixture,
        pub(crate) blog: Fixture,
    }

    fn named(name: &str) -> NewRepo {
        NewRepo {
            name: name.to_owned(),
            path: format!("/code/{name}"),
            remote: (name != "api").then(|| format!("github.com/acme/{name}")),
        }
    }

    pub(crate) async fn shop(dir: &TempDir) -> Shop {
        let store = open(dir).await;
        let node = store.node_id().await.unwrap();
        let account = store
            .add_account(node, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap()
            .id;
        let shop = store.add_project(node, "shop", None).await;
        let shop = shop.unwrap().unwrap().id;
        let mut fixtures = Vec::new();
        for name in ["api", "web"] {
            let added = store.add_repo(node, "shop", named(name)).await;
            fixtures.push((shop, added.unwrap().unwrap().id));
        }
        let blog = store.add_project(node, "blog", Some(named("blog"))).await;
        let blog = blog.unwrap().unwrap();
        fixtures.push((blog.id, blog.repos[0].id));
        for (at, (project, repo)) in (1..).zip([
            (None, None),
            (Some("shop"), None),
            (Some("shop"), Some("api")),
            (Some("shop"), Some("web")),
            (Some("blog"), None),
            (Some("blog"), Some("blog")),
        ]) {
            let text = repo.or(project).unwrap_or("profile").to_owned();
            let (project, repo) = (project.map(str::to_owned), repo.map(str::to_owned));
            store
                .set_rules(project.clone(), repo.clone(), text.clone())
                .await
                .unwrap()
                .unwrap();
            store
                .set_property(
                    project.clone(),
                    repo.clone(),
                    Key::Test,
                    Value::Text(text.clone()),
                )
                .await
                .unwrap()
                .unwrap();
            if project.is_some() {
                store
                    .add_decision(node, project, repo.clone(), text.clone())
                    .await
                    .unwrap()
                    .unwrap();
            }
            if repo.is_some() {
                store
                    .keep_scan(node, &format!("/code/{text}"), None, scan(at))
                    .await
                    .unwrap();
            }
        }
        let [api, web, blog] = [0, 1, 2].map(|at: usize| Fixture {
            node,
            project: fixtures[at].0,
            repo: fixtures[at].1,
            account,
        });
        Shop {
            store,
            api,
            web,
            blog,
        }
    }

    fn texts(dir: &TempDir, query: &str) -> Vec<String> {
        sql(dir)
            .prepare(query)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Whose rules, properties, decisions and scans are in the database, and the paths of the repos.
    fn left(dir: &TempDir) -> [Vec<String>; 5] {
        [
            "SELECT text FROM rules ORDER BY rowid",
            "SELECT value FROM property ORDER BY rowid",
            "SELECT text FROM decision ORDER BY rowid",
            "SELECT COALESCE(remote_url, 'of a repo') FROM repo_scan ORDER BY rowid",
            "SELECT path FROM repo_path ORDER BY rowid",
        ]
        .map(|query| texts(dir, query))
    }

    fn strings<const N: usize>(texts: [&str; N]) -> Vec<String> {
        texts.map(str::to_owned).to_vec()
    }

    /// A clone of `fixture` that has ended and is removed.
    pub(crate) async fn removed_clone(store: &Store, fixture: &Fixture, session: &str) -> Clone {
        let clone = add(store, fixture, session).await;
        remove_clone(store, &clone).await;
        clone
    }

    async fn remove_clone(store: &Store, clone: &Clone) {
        store
            .set_clone_state(clone.id, State::Done, None)
            .await
            .unwrap();
        store.remove_clone(clone.id).await.unwrap().unwrap();
    }

    pub(crate) async fn remove_shop(store: &Store) -> (Removed, Gone) {
        store.remove_project("shop", false).await.unwrap().unwrap()
    }

    pub(crate) async fn remove_web(store: &Store) -> (Removed, Gone) {
        let removed = store.remove_repo("shop", "web", false).await;
        removed.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_project_goes_with_its_repos_and_what_belongs_to_them_and_leaves_the_rest() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, api, web, ..
        } = shop(&dir).await;
        removed_clone(&store, &web, "s1").await;

        let (removed, gone) = remove_shop(&store).await;

        assert_eq!(
            removed,
            Removed {
                repos: strings(["api", "web"]),
                rules: true,
                properties: 3,
                decisions: 3,
                scans: 2,
            }
        );
        assert_eq!(
            gone,
            Gone {
                projects: vec![web.project],
                repos: vec![api.repo, web.repo],
            }
        );
        assert_eq!(
            left(&dir),
            [
                strings(["profile", "blog", "blog"]),
                strings(["profile", "blog", "blog"]),
                strings(["blog", "blog"]),
                strings(["github.com/acme/blog"]),
                strings(["/code/blog"]),
            ]
        );
        let listed = store.projects(web.node).await.unwrap();
        let names: Vec<&str> = listed.iter().map(|project| project.name.as_str()).collect();
        assert_eq!(names, ["blog"]);
        drop(store);
        let mut kept = open(&dir).await.gone().await.unwrap();
        kept.repos.sort_by_key(|id| *id != api.repo);
        assert_eq!(kept, gone);
    }

    #[tokio::test]
    async fn a_repo_goes_with_what_belongs_to_it_and_leaves_its_project() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        removed_clone(&store, &web, "s1").await;

        let (removed, gone) = remove_web(&store).await;

        assert_eq!(
            removed,
            Removed {
                repos: strings(["web"]),
                rules: true,
                properties: 1,
                decisions: 1,
                scans: 1,
            }
        );
        let ids = Gone {
            projects: Vec::new(),
            repos: vec![web.repo],
        };
        assert_eq!((&gone, store.gone().await.unwrap()), (&ids, ids.clone()));
        let others = ["profile", "shop", "api", "blog", "blog"];
        assert_eq!(
            left(&dir),
            [
                strings(others),
                strings(others),
                strings(["shop", "api", "blog", "blog"]),
                strings(["of a repo", "github.com/acme/blog"]),
                strings(["/code/api", "/code/blog"]),
            ]
        );
        let listed = store.projects(web.node).await.unwrap();
        assert_eq!(
            (listed[1].name.as_str(), listed[1].repos.len()),
            ("shop", 1)
        );
    }

    #[tokio::test]
    async fn logs_what_goes_as_deletes_and_the_row_that_stays_as_an_upsert() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        let before = change_log(&dir).len();

        remove_web(&store).await;

        let logged: Vec<(String, String)> = change_log(&dir)[before..]
            .iter()
            .map(|row| (row.op.clone(), row.entity.clone()))
            .collect();
        let row = |op: &str, entity: &str| (op.to_owned(), entity.to_owned());
        assert_eq!(
            logged,
            [
                row("delete", "decision"),
                row("delete", "rules"),
                row("delete", "property"),
                row("delete", "repo_scan"),
                row("delete", "repo_path"),
                row("upsert", "repo"),
            ]
        );
        assert_eq!(
            change_log(&dir).pop().unwrap().fields,
            json!({
                "id": web.repo,
                "name": web.repo,
                "removed_name": "web",
                "remote_url": null,
                "last_decision": 3,
            })
        );
    }

    #[tokio::test]
    async fn a_dry_run_tells_the_same_and_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let Shop { store, .. } = shop(&dir).await;
        let before = (left(&dir), change_log(&dir).len());

        let (repo, no_repo) = store
            .remove_repo("shop", "web", true)
            .await
            .unwrap()
            .unwrap();
        let (project, nothing) = store.remove_project("shop", true).await.unwrap().unwrap();

        assert_eq!((left(&dir), change_log(&dir).len()), before);
        assert_eq!((no_repo, nothing), (Gone::default(), Gone::default()));
        assert_eq!(project, remove_shop(&store).await.0);
        assert_eq!((repo.repos, repo.decisions), (strings(["web"]), 1));
    }

    #[tokio::test]
    async fn a_clone_on_the_list_keeps_its_repo_and_its_project_also_once_it_has_ended() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, api, web, ..
        } = shop(&dir).await;
        let running = add(&store, &web, "s1").await;
        let ended = add(&store, &web, "s2").await;
        store
            .set_clone_state(ended.id, State::Done, None)
            .await
            .unwrap();
        removed_clone(&store, &api, "s3").await;
        let before = (left(&dir), change_log(&dir).len());

        let project = store.remove_project("shop", false).await.unwrap();
        let repo = store.remove_repo("shop", "web", false).await.unwrap();
        let dry_run = store.remove_project("shop", true).await.unwrap();

        let clones = vec![Handle::new(1), Handle::new(2)];
        let refused = project::RemoveError::HasClones {
            name: "shop".to_owned(),
            clones: clones.clone(),
        };
        assert_eq!((project, dry_run), (Err(refused.clone()), Err(refused)));
        assert_eq!(
            repo,
            Err(repo::RemoveError::HasClones {
                project: "shop".to_owned(),
                name: "web".to_owned(),
                clones,
            })
        );
        assert_eq!((left(&dir), change_log(&dir).len()), before);
        store
            .remove_repo("shop", "api", false)
            .await
            .unwrap()
            .unwrap();
        remove_clone(&store, &running).await;
        remove_clone(&store, &ended).await;
        remove_shop(&store).await;
    }

    #[tokio::test]
    async fn names_the_project_or_the_repo_it_does_not_know_also_one_that_is_removed() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        remove_web(&store).await;
        let project = |name: &str| project::RemoveError::UnknownProject {
            name: name.to_owned(),
        };
        let repo = |name: &str| repo::RemoveError::UnknownRepo {
            project: "shop".to_owned(),
            name: name.to_owned(),
        };
        let id = web.repo.to_string();

        for name in ["web", id.as_str(), "docs"] {
            let removed = store.remove_repo("shop", name, false).await.unwrap();
            assert_eq!(removed, Err(repo(name)));
        }
        remove_shop(&store).await;
        let id = web.project.to_string();
        for name in ["shop", id.as_str(), "crm"] {
            let removed = store.remove_project(name, false).await.unwrap();
            assert_eq!(removed, Err(project(name)));
        }
        let of_removed = store.remove_repo("shop", "api", false).await.unwrap();
        assert_eq!(
            of_removed,
            Err(repo::RemoveError::UnknownProject {
                name: "shop".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn nothing_is_added_under_the_id_that_a_removed_row_has_as_its_name() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        remove_web(&store).await;
        let repo = Some(web.repo.to_string());
        let shop = Some("shop".to_owned());

        let rules = store.set_rules(shop.clone(), repo.clone(), "x".to_owned());
        let decision = store.add_decision(web.node, shop, repo, "x".to_owned());
        assert!(rules.await.unwrap().is_err());
        assert!(decision.await.unwrap().is_err());
        remove_shop(&store).await;
        let project = web.project.to_string();
        let added = store.add_repo(web.node, &project, named("web")).await;
        let rules = store.set_rules(Some(project), None, "x".to_owned()).await;

        assert!(added.unwrap().is_err());
        assert!(rules.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_project_without_anything_goes_as_well() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node = store.node_id().await.unwrap();
        store
            .add_project(node, "shop", None)
            .await
            .unwrap()
            .unwrap();

        let (removed, _) = remove_shop(&store).await;

        assert_eq!(
            removed,
            Removed {
                repos: Vec::new(),
                rules: false,
                properties: 0,
                decisions: 0,
                scans: 0,
            }
        );
        assert_eq!(store.projects(node).await.unwrap(), []);
    }

    #[tokio::test]
    async fn rules_without_a_text_do_not_count_as_rules() {
        let dir = TempDir::new().unwrap();
        let Shop { store, .. } = shop(&dir).await;
        store
            .set_rules(
                Some("shop".to_owned()),
                Some("web".to_owned()),
                String::new(),
            )
            .await
            .unwrap()
            .unwrap();

        let (removed, _) = remove_web(&store).await;

        assert!(!removed.rules);
        assert!(!left(&dir)[0].contains(&String::new()));
    }

    #[tokio::test]
    async fn the_name_the_path_and_the_remote_are_free_again_every_time() {
        let dir = TempDir::new().unwrap();
        let Shop { store, blog, .. } = shop(&dir).await;

        for _ in 0..2 {
            remove_web(&store).await;
            let back = store.add_repo(blog.node, "shop", named("web")).await;
            assert_eq!(back.unwrap().unwrap().remote.as_deref(), Some(WEB));
        }
        remove_web(&store).await;
        let elsewhere = store.add_repo(blog.node, "blog", named("web")).await;
        elsewhere.unwrap().unwrap();
        for _ in 0..2 {
            remove_shop(&store).await;
            let again = store.add_project(blog.node, "shop", Some(named("api")));
            let again = again.await.unwrap().unwrap();
            let rules = store.rules(Some("shop".to_owned()), None).await.unwrap();
            assert_eq!(rules.unwrap()[1].text, "");
            let decisions = store.decisions(blog.node, Some("shop".to_owned()), true);
            assert_eq!(decisions.await.unwrap().unwrap().decisions, []);
            assert_eq!(store.last_scan(&again.repos[0]).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn a_chain_of_decisions_goes_and_its_numbers_do_not_come_back() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        let shop = Some("shop".to_owned());
        for (number, text) in [(3, "second"), (4, "third")] {
            store
                .supersede_decision(web.node, shop.clone(), Number::new(number), text.to_owned())
                .await
                .unwrap()
                .unwrap();
        }

        let (removed, _) = remove_web(&store).await;

        assert_eq!(removed.decisions, 3);
        let next = store
            .add_decision(web.node, shop.clone(), None, "next".to_owned())
            .await
            .unwrap()
            .unwrap();
        let listed = store.decisions(web.node, shop, true).await.unwrap();
        let numbers: Vec<(u32, Status)> = listed
            .unwrap()
            .decisions
            .iter()
            .map(|decision| (decision.number.get(), decision.status))
            .collect();
        assert_eq!(next.number, Number::new(6));
        assert_eq!(
            numbers,
            [
                (1, Status::Accepted),
                (2, Status::Accepted),
                (6, Status::Accepted)
            ]
        );
    }

    #[tokio::test]
    async fn the_handoffs_and_searches_its_clones_have_due_or_failed_are_skipped() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, web, blog, ..
        } = shop(&dir).await;
        let failed = removed_clone(&store, &web, "s1").await;
        record(&store, &failed, "SessionEnd", 1).await;
        let due = store.due_handoff(web.node).await.unwrap().unwrap();
        let reason = || "no answer".to_owned();
        let end = HandoffEnd::Failed { reason: reason() };
        store
            .end_handoff(due.id, end, Usage::default())
            .await
            .unwrap();
        let search = store.due_search(web.node).await.unwrap().unwrap();
        let end = SearchEnd::Failed { reason: reason() };
        store
            .end_search(search.id, end, Usage::default())
            .await
            .unwrap();
        let due = removed_clone(&store, &web, "s2").await;
        record(&store, &due, "SessionEnd", 2).await;
        let other = removed_clone(&store, &blog, "s3").await;
        record(&store, &other, "SessionEnd", 3).await;

        remove_web(&store).await;

        for table in ["handoff", "decision_search"] {
            let states =
                format!("SELECT state || COALESCE(': ' || reason, '') FROM {table} ORDER BY rowid");
            assert_eq!(texts(&dir, &states), ["skipped", "skipped", "due"]);
        }
    }

    #[tokio::test]
    async fn what_a_turn_used_while_its_repo_was_removed_counts_and_its_result_does_not() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        let clone = removed_clone(&store, &web, "s1").await;
        record(&store, &clone, "SessionEnd", 1).await;
        let handoff = store.due_handoff(web.node).await.unwrap().unwrap();
        let skipped = HandoffEnd::Skipped;
        store
            .end_handoff(handoff.id, skipped, Usage::default())
            .await
            .unwrap();
        let search = store.due_search(web.node).await.unwrap().unwrap();
        remove_web(&store).await;
        let before = left(&dir);

        let lists = crate::HandoffLists {
            done: vec!["Added the export.".to_owned()],
            ..crate::HandoffLists::default()
        };
        store
            .end_handoff(handoff.id, HandoffEnd::Written(lists), USED)
            .await
            .unwrap();
        let found = SearchEnd::Done(vec![found("Exports are CSV files.", None)]);
        let added = store.end_search(search.id, found, USED).await.unwrap();

        assert_eq!((added, left(&dir)), (0, before));
        for table in ["handoff", "decision_search"] {
            let states = texts(&dir, &format!("SELECT state FROM {table}"));
            assert_eq!(states, ["skipped"]);
        }
        let usage = store.project_usage(web.node, 0, None).await.unwrap();
        assert_eq!((usage[0].handoffs, usage[0].decisions), (USED, USED));
    }

    #[tokio::test]
    async fn no_clone_is_added_to_a_removed_repo_or_project_and_no_handle_is_used_up() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store,
            api,
            web,
            blog,
        } = shop(&dir).await;
        let add_to = async |fixture: &Fixture, session: &str| {
            store
                .add_clone(fixture.node, new_clone(fixture, session), |handle| {
                    format!("branch-{handle}")
                })
                .await
                .unwrap()
        };

        remove_web(&store).await;
        let to_web = add_to(&web, "s1").await;
        remove_shop(&store).await;
        let to_api = add_to(&api, "s2").await;
        let to_blog = add_to(&blog, "s3").await;

        assert_eq!((to_web, to_api), (None, None));
        assert_eq!(to_blog.unwrap().handle, Handle::new(1));
    }

    #[tokio::test]
    async fn the_only_project_left_needs_no_name_and_the_only_repo_left_has_no_others() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, api, web, ..
        } = shop(&dir).await;
        let clone = removed_clone(&store, &api, "s1").await;
        record(&store, &clone, "SessionEnd", 1).await;
        let due = store.due_handoff(web.node).await.unwrap().unwrap();
        store
            .end_handoff(due.id, HandoffEnd::Skipped, Usage::default())
            .await
            .unwrap();
        let several = async || {
            let due = store.due_search(web.node).await.unwrap().unwrap();
            due.several_repos
        };
        let before = several().await;

        remove_web(&store).await;

        assert_eq!((before, several().await), (true, false));
        store.remove_project("blog", false).await.unwrap().unwrap();
        let listed = store.decisions(web.node, None, true).await.unwrap();
        assert_eq!(listed.unwrap().project, "shop");
    }

    #[tokio::test]
    async fn a_step_that_a_clone_of_a_removed_repo_left_still_names_that_repo() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, api, web, ..
        } = shop(&dir).await;
        let in_web = removed_clone(&store, &web, "s1").await;
        let in_api = add(&store, &api, "s2").await;
        record(&store, &in_api, "SessionEnd", 1).await;
        let due = store.due_handoff(web.node).await.unwrap().unwrap();
        let lists = crate::HandoffLists {
            next_steps: vec![crate::HandoffItem {
                text: "Show the total.".to_owned(),
                clone: in_web.id,
            }],
            ..crate::HandoffLists::default()
        };
        store
            .end_handoff(due.id, HandoffEnd::Written(lists), USED)
            .await
            .unwrap();

        remove_web(&store).await;

        let last = store
            .last_handoff(HandoffsOf::Clone(in_api.id), &[handoff::State::Written])
            .await
            .unwrap();
        let repos = last.unwrap().repos;
        assert_eq!(repos.get(&in_web.handle).map(String::as_str), Some("web"));
    }

    #[tokio::test]
    async fn a_removed_repos_handoff_is_still_found_and_a_removed_projects_is_not() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        let clone = removed_clone(&store, &web, "s1").await;
        record(&store, &clone, "SessionEnd", 1).await;
        let due = store.due_handoff(web.node).await.unwrap().unwrap();
        let written = HandoffEnd::Written(crate::HandoffLists::default());
        store
            .end_handoff(due.id, written, Usage::default())
            .await
            .unwrap();

        remove_web(&store).await;

        let found = store.clone_or_removed(web.node, clone.handle).await;
        let found = found.unwrap().unwrap();
        assert_eq!((found.project, found.repo), ("shop".into(), "web".into()));
        let last = store
            .last_handoff(HandoffsOf::Clone(clone.id), &[handoff::State::Written])
            .await
            .unwrap();
        assert_eq!(last.unwrap().repo, "web");
        remove_shop(&store).await;
        let found = store.clone_or_removed(web.node, clone.handle).await;
        assert_eq!(found.unwrap(), None);
        let elsewhere = store.clone_or_removed(Ulid::generate(), clone.handle).await;
        assert_eq!(elsewhere.unwrap(), None);
    }
}
