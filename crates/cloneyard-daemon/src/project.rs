use anyhow::Context as _;
use cloneyard_api::project::{
    AddError, AddParams, ListResult, Project, RemoveError, RemoveParams, Removed,
};

use crate::node::Node;
use crate::removal;
use crate::repo::{self, NotFound};

/// Adds a project, with the repo whose working tree holds the path, at its top level with symlinks resolved, when there is a path.
pub(crate) async fn add(
    node: &Node,
    params: AddParams,
) -> anyhow::Result<Result<Project, AddError>> {
    let AddParams { path, name } = params;
    let repo = match path {
        None => None,
        Some(path) => match repo::find(&path).await? {
            Ok(repo) => Some(repo),
            Err(NotFound::PathNotAbsolute) => {
                return Ok(Err(AddError::PathNotAbsolute { path }));
            }
            Err(NotFound::NotInWorkTree) => return Ok(Err(AddError::NotInWorkTree { path })),
        },
    };
    let name = name
        .or_else(|| repo.as_ref().map(|repo| repo.name.clone()))
        .context("a project needs a name or a path")?;
    node.store.add_project(node.id, &name, repo).await
}

pub(crate) async fn list(node: &Node) -> anyhow::Result<ListResult> {
    Ok(ListResult {
        projects: node.store.projects(node.id).await?,
    })
}

/// Removes the project with its repos and then deletes the files that Cloneyard wrote for its clones, so a daemon that is cut in between finishes at its next start.
pub(crate) async fn remove(
    node: &Node,
    params: RemoveParams,
) -> anyhow::Result<Result<Removed, RemoveError>> {
    let RemoveParams { name, dry_run } = params;
    let (removed, gone) = match node.store.remove_project(&name, dry_run).await? {
        Ok(removed) => removed,
        Err(error) => return Ok(Err(error)),
    };
    if !dry_run {
        tracing::info!(project = name, "removed a project");
    }
    removal::clear(node, gone, &format!("project {name}")).await?;
    Ok(Ok(removed))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use cloneyard_api::project::{Add, AddError, AddParams, List, ListResult, Project};
    use cloneyard_rpc::{ClientError, Error};
    use tempfile::TempDir;

    use crate::router::tests::{TestClient, connect, open_node};

    fn repo(path: &Path) -> PathBuf {
        crate::repo::tests::repo(path, None)
    }

    fn params(path: &Path, name: Option<&str>) -> AddParams {
        AddParams {
            path: Some(path.to_str().unwrap().to_owned()),
            name: name.map(str::to_owned),
        }
    }

    async fn client(dir: &TempDir) -> TestClient {
        connect(open_node(dir).await)
    }

    async fn add(client: &mut TestClient, path: &Path) -> Project {
        client.request::<Add>(params(path, None)).await.unwrap()
    }

    async fn error_of(client: &mut TestClient, params: AddParams) -> AddError {
        match client.request::<Add>(params).await {
            Err(ClientError::Method(error)) => error,
            other => panic!("expected an error of project.add, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn adds_the_repo_of_a_subdirectory_named_after_its_top_level() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join("app"));
        fs::create_dir(top_level.join("src")).unwrap();
        let mut client = client(&dir).await;

        let project = add(&mut client, &top_level.join("src")).await;

        let [repo] = project.repos.as_slice() else {
            panic!("{project:?}");
        };
        assert_eq!(project.name, "app");
        assert_eq!(repo.name, "app");
        assert_eq!(Path::new(&repo.path), top_level);
    }

    #[tokio::test]
    async fn names_the_project_as_asked_and_the_repo_after_its_directory() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join("app"));
        let mut client = client(&dir).await;

        let project = client
            .request::<Add>(params(&top_level, Some("web")))
            .await
            .unwrap();

        assert_eq!(project.name, "web");
        assert_eq!(project.repos[0].name, "app");
    }

    #[tokio::test]
    async fn adds_a_project_without_a_repo_from_a_name_alone() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let project = client
            .request::<Add>(AddParams {
                path: None,
                name: Some("crm".to_owned()),
            })
            .await
            .unwrap();

        let listed = client.request::<List>(()).await.unwrap();
        assert_eq!((project.name.as_str(), project.repos.len()), ("crm", 0));
        assert_eq!(listed.projects, [project]);
    }

    #[tokio::test]
    async fn refuses_params_without_a_name_or_a_path_as_invalid() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let result = client
            .request::<Add>(AddParams {
                path: None,
                name: None,
            })
            .await;

        match result {
            Err(ClientError::Rpc(error)) => assert_eq!(
                (error.code, error.data),
                (
                    Error::INVALID_PARAMS,
                    Some("a project needs a name or a path".into())
                )
            ),
            other => panic!("expected invalid params, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn lists_the_projects_it_added() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        let web = add(&mut client, &repo(&dir.path().join("web"))).await;
        let api = add(&mut client, &repo(&dir.path().join("api"))).await;

        let listed = client.request::<List>(()).await.unwrap();

        assert_eq!(
            listed,
            ListResult {
                projects: vec![api, web]
            }
        );
    }

    #[tokio::test]
    async fn refuses_a_relative_path() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let error = error_of(&mut client, params(Path::new("app"), None)).await;

        assert_eq!(
            error,
            AddError::PathNotAbsolute {
                path: "app".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn refuses_a_path_outside_a_git_working_tree() {
        let dir = TempDir::new().unwrap();
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();
        let mut client = client(&dir).await;

        let error = error_of(&mut client, params(&notes, None)).await;

        assert_eq!(
            error,
            AddError::NotInWorkTree {
                path: notes.to_str().unwrap().to_owned()
            }
        );
    }

    #[tokio::test]
    async fn refuses_a_repo_already_in_a_project_when_reached_through_a_symlink() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join("app"));
        let link = dir.path().join("link");
        symlink(&top_level, &link).unwrap();
        let mut client = client(&dir).await;
        add(&mut client, &top_level).await;

        let error = error_of(&mut client, params(&link, Some("other"))).await;

        assert_eq!(
            error,
            AddError::RepoTaken {
                path: top_level.to_str().unwrap().to_owned(),
                project: "app".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn adds_the_remote_of_the_repo_and_refuses_a_second_checkout_of_it() {
        let dir = TempDir::new().unwrap();
        let ssh = "git@github.com:acme/app.git";
        let first = crate::repo::tests::repo(&dir.path().join("app"), Some(ssh));
        let https = "https://github.com/acme/app";
        let second = crate::repo::tests::repo(&dir.path().join("app-2"), Some(https));
        let mut client = client(&dir).await;

        let project = add(&mut client, &first).await;
        let error = error_of(&mut client, params(&second, None)).await;

        assert_eq!(
            project.repos[0].remote.as_deref(),
            Some("github.com/acme/app")
        );
        assert_eq!(
            error,
            AddError::RemoteTaken {
                remote: "github.com/acme/app".to_owned(),
                project: "app".to_owned(),
                repo: "app".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn refuses_a_name_that_another_project_has() {
        let dir = TempDir::new().unwrap();
        let first = repo(&dir.path().join("code").join("app"));
        let second = repo(&dir.path().join("fork").join("app"));
        let mut client = client(&dir).await;
        add(&mut client, &first).await;

        let error = error_of(&mut client, params(&second, None)).await;

        assert_eq!(
            error,
            AddError::NameTaken {
                name: "app".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn fails_as_an_internal_error_on_a_top_level_that_is_not_utf_8() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join(OsStr::from_bytes(b"caf\xe9")));
        let link = dir.path().join("link");
        symlink(&top_level, &link).unwrap();
        let mut client = client(&dir).await;

        let result = client.request::<Add>(params(&link, None)).await;

        match result {
            Err(ClientError::Rpc(error)) => assert_eq!(
                error,
                Error::internal(format!("{} is not valid UTF-8", top_level.display()))
            ),
            other => panic!("expected an internal error, got {other:?}"),
        }
    }
}
