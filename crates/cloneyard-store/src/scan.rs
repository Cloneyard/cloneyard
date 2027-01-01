use anyhow::Context as _;
use cloneyard_api::project::Repo;
use cloneyard_api::repo::ScanResult;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::json;
use ulid::Ulid;

use crate::store::Store;
use crate::write::{Changes, Entity};

/// What a scan is kept under.
enum Key {
    Remote(String),
    Repo(String),
}

impl Store {
    /// Keeps `scan` of the repo whose top level is `path` on node `node_id`, in place of the one kept before: under the remote of the repo with that path, or of `origin` when no repo has it, and with the repo itself when it has no remote; a path in no repo without an `origin` keeps nothing. The scan comes back with the remote it is kept under.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn keep_scan(
        &self,
        node_id: Ulid,
        path: &str,
        origin: Option<String>,
        mut scan: ScanResult,
    ) -> anyhow::Result<ScanResult> {
        let path = path.to_owned();
        let context = format!("cannot keep the scan of {path}");
        self.write(move |changes| {
            let repo: Option<(String, Option<String>)> = changes
                .query_row(
                    "SELECT repo.id, repo.remote_url FROM repo_path \
                     JOIN repo ON repo.id = repo_path.repo_id \
                     WHERE repo_path.node_id = ?1 AND repo_path.path = ?2",
                    (node_id.to_string(), &path),
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let key = match (repo, origin) {
                (Some((_, Some(remote))), _) | (None, Some(remote)) => Key::Remote(remote),
                (Some((id, None)), _) => Key::Repo(id),
                (None, None) => {
                    scan.remote = None;
                    return Ok(scan);
                }
            };
            scan.remote = match &key {
                Key::Remote(remote) => Some(remote.clone()),
                Key::Repo(_) => None,
            };
            write_scan(changes, &key, &scan)?;
            Ok(scan)
        })
        .await
        .context(context)
    }

    /// The last scan of `repo`: the one kept under its remote, or else the one kept with it.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds a scan that doesn't parse.
    pub async fn last_scan(&self, repo: &Repo) -> anyhow::Result<Option<ScanResult>> {
        let id = repo.id.to_string();
        let remote = repo.remote.clone();
        let name = repo.name.clone();
        self.call(move |connection| {
            if let Some(remote) = remote
                && let Some(scan) = read_scan(connection, "remote_url", &remote)?
            {
                return Ok(Some(scan));
            }
            read_scan(connection, "repo_id", &id)
        })
        .await
        .with_context(|| format!("cannot read the last scan of repo {name}"))
    }
}

fn write_scan(changes: &mut Changes<'_>, key: &Key, scan: &ScanResult) -> anyhow::Result<()> {
    let (column, value) = match key {
        Key::Remote(remote) => ("remote_url", remote),
        Key::Repo(id) => ("repo_id", id),
    };
    let kept: Option<String> = changes
        .query_row(
            &format!("SELECT id FROM repo_scan WHERE {column} = ?1"),
            [value],
            |row| row.get(0),
        )
        .optional()?;
    let result = serde_json::to_value(scan)?;
    match kept {
        Some(id) => changes.update(
            Entity::RepoScan,
            &[
                ("id", json!(id)),
                ("at", json!(scan.at)),
                ("result", result),
            ],
        ),
        None => changes.insert(
            Entity::RepoScan,
            &[
                ("id", json!(Ulid::generate())),
                (column, json!(value)),
                ("at", json!(scan.at)),
                ("result", result),
            ],
        ),
    }
}

fn read_scan(
    connection: &Connection,
    column: &str,
    value: &str,
) -> anyhow::Result<Option<ScanResult>> {
    let row: Option<(String, String)> = connection
        .query_row(
            &format!("SELECT id, result FROM repo_scan WHERE {column} = ?1"),
            [value],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(id, result)| {
        serde_json::from_str(&result).with_context(|| format!("invalid scan {id}"))
    })
    .transpose()
}

#[cfg(test)]
pub(crate) mod tests {
    use cloneyard_api::project::Repo;
    use cloneyard_api::repo::{Capped, Ci, History, ScanResult};
    use tempfile::TempDir;
    use ulid::Ulid;

    use crate::store::tests::{change_log, new_repo, open, sql};

    pub(crate) fn scan(at: i64) -> ScanResult {
        ScanResult {
            at,
            remote: None,
            head: Some("d207c66".to_owned()),
            branch: Some("main".to_owned()),
            history: History::default(),
            stack: Capped::default(),
            commands: Capped::default(),
            ci: Ci::default(),
            code: Capped::default(),
            licence: None,
            docs: Capped::default(),
            agent_files: vec!["CLAUDE.md".to_owned()],
        }
    }

    fn repo_with(remote: Option<&str>) -> Repo {
        Repo {
            id: Ulid::generate(),
            name: "app".to_owned(),
            path: "/code/app".to_owned(),
            remote: remote.map(str::to_owned),
        }
    }

    fn rows(dir: &TempDir) -> Vec<(String, Option<String>, Option<String>, i64)> {
        sql(dir)
            .prepare("SELECT id, repo_id, remote_url, at FROM repo_scan ORDER BY rowid")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[tokio::test]
    async fn keeps_a_scan_under_its_origin_and_reads_it_back_after_reopening() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();

        let kept = store
            .keep_scan(
                node_id,
                "/tmp/clone",
                Some("github.com/acme/app".to_owned()),
                scan(1),
            )
            .await
            .unwrap();
        drop(store);
        let read = open(&dir)
            .await
            .last_scan(&repo_with(Some("github.com/acme/app")))
            .await
            .unwrap();

        assert_eq!(kept.remote.as_deref(), Some("github.com/acme/app"));
        assert_eq!(read, Some(kept));
    }

    #[tokio::test]
    async fn a_second_scan_replaces_the_first_in_its_row_and_each_is_logged() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();
        let origin = Some("github.com/acme/app".to_owned());
        store
            .keep_scan(node_id, "/tmp/a", origin.clone(), scan(1))
            .await
            .unwrap();
        let first = rows(&dir);

        let second = store
            .keep_scan(node_id, "/tmp/b", origin, scan(2))
            .await
            .unwrap();

        let rows = rows(&dir);
        assert_eq!(
            rows,
            [(
                first[0].0.clone(),
                None,
                Some("github.com/acme/app".to_owned()),
                2
            )]
        );
        let id = first[0].0.clone();
        let logged: Vec<(String, String, serde_json::Value)> = change_log(&dir)
            .into_iter()
            .filter(|row| row.entity == "repo_scan")
            .map(|row| (row.entity_id, row.op, row.fields["at"].clone()))
            .collect();
        assert_eq!(
            logged,
            [
                (id.clone(), "upsert".to_owned(), 1.into()),
                (id, "upsert".to_owned(), 2.into()),
            ]
        );
        assert_eq!(
            store
                .last_scan(&repo_with(Some("github.com/acme/app")))
                .await
                .unwrap(),
            Some(second)
        );
    }

    #[tokio::test]
    async fn a_repo_in_a_project_keeps_its_scan_under_its_recorded_remote_or_else_with_itself() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();
        let mut with_remote = new_repo("/code/app");
        with_remote.remote = Some("github.com/acme/app".to_owned());
        let app = store
            .add_project(node_id, "app", Some(with_remote))
            .await
            .unwrap()
            .unwrap();
        let local = store
            .add_project(node_id, "local", Some(new_repo("/code/local")))
            .await
            .unwrap()
            .unwrap();
        let origin = Some("github.com/acme/renamed".to_owned());

        let app_scan = store
            .keep_scan(node_id, "/code/app", origin.clone(), scan(1))
            .await
            .unwrap();
        let local_scan = store
            .keep_scan(node_id, "/code/local", origin, scan(2))
            .await
            .unwrap();

        assert_eq!(app_scan.remote.as_deref(), Some("github.com/acme/app"));
        assert_eq!(local_scan.remote, None);
        assert_eq!(
            store.last_scan(&app.repos[0]).await.unwrap(),
            Some(app_scan)
        );
        assert_eq!(
            store.last_scan(&local.repos[0]).await.unwrap(),
            Some(local_scan)
        );
        let keys: Vec<(Option<String>, Option<String>)> = rows(&dir)
            .into_iter()
            .map(|(_, repo, remote, _)| (repo, remote))
            .collect();
        assert_eq!(
            keys,
            [
                (None, Some("github.com/acme/app".to_owned())),
                (Some(local.repos[0].id.to_string()), None),
            ]
        );
    }

    #[tokio::test]
    async fn a_repo_added_after_its_remote_was_scanned_reads_that_scan() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();
        let kept = store
            .keep_scan(
                node_id,
                "/tmp/clone",
                Some("github.com/acme/app".to_owned()),
                scan(1),
            )
            .await
            .unwrap();
        let mut repo = new_repo("/code/app");
        repo.remote = Some("github.com/acme/app".to_owned());

        let added = store
            .add_project(node_id, "app", Some(repo))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(store.last_scan(&added.repos[0]).await.unwrap(), Some(kept));
    }

    #[tokio::test]
    async fn a_path_in_no_repo_without_an_origin_keeps_nothing() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();

        let kept = store
            .keep_scan(node_id, "/tmp/notes", None, scan(1))
            .await
            .unwrap();

        assert_eq!(kept, scan(1));
        assert_eq!(rows(&dir), []);
    }

    #[tokio::test]
    async fn names_the_scan_that_does_not_parse() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node_id = store.node_id().await.unwrap();
        store
            .keep_scan(
                node_id,
                "/tmp/clone",
                Some("github.com/acme/app".to_owned()),
                scan(1),
            )
            .await
            .unwrap();
        let (id, ..) = rows(&dir).remove(0);
        sql(&dir)
            .execute("UPDATE repo_scan SET result = '{}'", [])
            .unwrap();

        let error = store
            .last_scan(&repo_with(Some("github.com/acme/app")))
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}").split(": missing").next().unwrap(),
            format!("cannot read the last scan of repo app: invalid scan {id}")
        );
    }

    #[test]
    fn a_scan_row_has_exactly_one_key() {
        let dir = TempDir::new().unwrap();
        drop(
            crate::schema::open(
                &dir.path().join("cloneyard.db"),
                crate::schema::migrations(),
            )
            .unwrap(),
        );
        let connection = sql(&dir);
        let insert = |repo: Option<&str>, remote: Option<&str>| {
            connection.execute(
                "INSERT INTO repo_scan (id, repo_id, remote_url, at, result) VALUES (?1, ?2, ?3, 0, '{}')",
                (Ulid::generate().to_string(), repo, remote),
            )
        };

        assert!(insert(None, None).is_err());
        assert!(insert(None, Some("github.com/acme/app")).is_ok());
    }
}
