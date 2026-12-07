use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, bail};
use cloneyard_store::{NewRepo, Store};
use tokio::process::Command;
use ulid::Ulid;

/// Why a path gives no repo.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotFound {
    PathNotAbsolute,
    NotInWorkTree,
}

/// The repo whose working tree holds `path`: its top level with symlinks resolved, named after its directory, with its remote.
pub(crate) async fn find(path: &str) -> anyhow::Result<Result<NewRepo, NotFound>> {
    if !Path::new(path).is_absolute() {
        return Ok(Err(NotFound::PathNotAbsolute));
    }
    let Some(canonical) = top_level(Path::new(path)).await? else {
        return Ok(Err(NotFound::NotInWorkTree));
    };
    let top_level = canonical
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", canonical.display()))?;
    // Only / has no file name.
    let name = canonical
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(top_level);
    Ok(Ok(NewRepo {
        name: name.to_owned(),
        path: top_level.to_owned(),
        remote: remote(&canonical).await?,
    }))
}

/// Gives each repo with a path on node `node_id` and no remote the remote of its `origin`, as repos added before remotes were recorded have none; one whose path is gone or whose remote another repo has keeps none, with a warning.
pub(crate) async fn fill_remotes(store: &Store, node_id: Ulid) -> anyhow::Result<()> {
    for project in store.projects(node_id).await? {
        for repo in project
            .repos
            .into_iter()
            .filter(|repo| repo.remote.is_none())
        {
            let remote = match remote(Path::new(&repo.path)).await {
                Ok(Some(remote)) => remote,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(
                        project = %project.name,
                        repo = %repo.name,
                        "cannot fill in the remote of a repo: {error:#}"
                    );
                    continue;
                }
            };
            if let Err(owner) = store.set_repo_remote(repo.id, &remote).await? {
                tracing::warn!(
                    project = %project.name,
                    repo = %repo.name,
                    remote,
                    "the remote is already in project {} as repo {}",
                    owner.project,
                    owner.repo
                );
            }
        }
    }
    Ok(())
}

/// The top level of the git working tree that holds `path`, or `None` when no working tree does.
async fn top_level(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("cannot run git in {}", path.display()))?;
    if !output.status.success() {
        return Ok(None);
    }
    let printed = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    let top_level = Path::new(OsStr::from_bytes(printed));
    let canonical = tokio::fs::canonicalize(top_level)
        .await
        .with_context(|| format!("cannot resolve {}", top_level.display()))?;
    Ok(Some(canonical))
}

/// The remote of the repo at `top_level`: its `origin` in [`normalize`]d form, or `None` when it has no `origin` or only a local one.
pub(crate) async fn remote(top_level: &Path) -> anyhow::Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(top_level)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("cannot run git in {}", top_level.display()))?;
    // git says so in the user's language, and with code 2.
    if output.status.code() == Some(2) {
        return Ok(None);
    }
    if !output.status.success() {
        bail!(
            "cannot read the origin of {}: {}",
            top_level.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    let url = std::str::from_utf8(&output.stdout)
        .with_context(|| format!("invalid origin of {}", top_level.display()))?;
    Ok(normalize(url.trim_end()))
}

/// The host and path of a remote's URL, such as `github.com/Cloneyard/cloneyard` for its SSH and HTTPS forms alike, without the user, a token, the port or `.git`; `None` for a local path, a `file://` URL and any other form.
pub(crate) fn normalize(url: &str) -> Option<String> {
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "ssh" | "git+ssh" | "ssh+git" | "git" | "http" | "https"
        ) {
            return None;
        }
        rest.split_once('/')?
    } else {
        // scp-like, as git reads it: a colon before any slash.
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (authority, path)
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{path}", host.to_ascii_lowercase()))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{NotFound, fill_remotes, find, normalize, remote};
    use crate::router::tests::{new_repo, open_node};

    /// A git repo at `path` with `origin` at `url`, when there is one.
    pub(crate) fn repo(path: &Path, origin: Option<&str>) -> PathBuf {
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
        let path = fs::canonicalize(path).unwrap();
        if let Some(url) = origin {
            git(&["-C", path.to_str().unwrap(), "remote", "add", "origin", url]);
        }
        path
    }

    fn git(args: &[&str]) {
        let status = Command::new("git").args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn normalizes_the_ssh_and_https_urls_of_one_remote_alike() {
        let urls = [
            "git@github.com:Cloneyard/cloneyard.git",
            "github.com:Cloneyard/cloneyard",
            "ssh://git@github.com/Cloneyard/cloneyard.git",
            "ssh://git@GitHub.com:22/Cloneyard/cloneyard",
            "git+ssh://git@github.com/Cloneyard/cloneyard.git",
            "https://github.com/Cloneyard/cloneyard",
            "https://x-access-token:ghp_secret@github.com/Cloneyard/cloneyard.git/",
            "HTTP://github.com/Cloneyard/cloneyard/",
            "git://github.com/Cloneyard/cloneyard.git",
        ];

        for url in urls {
            assert_eq!(
                normalize(url).as_deref(),
                Some("github.com/Cloneyard/cloneyard"),
                "{url}"
            );
        }
    }

    #[test]
    fn drops_the_port_and_keeps_the_case_of_the_path() {
        assert_eq!(
            [
                "ssh://git@gitlab.example.com:2222/crm/Backend.git",
                "https://gitlab.example.com/crm/Backend",
                "https://gitlab.example.com/crm/backend",
            ]
            .map(normalize),
            [
                Some("gitlab.example.com/crm/Backend".to_owned()),
                Some("gitlab.example.com/crm/Backend".to_owned()),
                Some("gitlab.example.com/crm/backend".to_owned()),
            ]
        );
    }

    #[test]
    fn gives_no_remote_for_a_local_url_or_another_form() {
        let urls = [
            "/srv/git/crm.git",
            "../crm.git",
            "crm",
            "./a:b",
            "file:///srv/git/crm.git",
            "hg::https://example.com/crm",
            "https://example.com",
            "git@example.com:",
            ":crm.git",
        ];

        for url in urls {
            assert_eq!(normalize(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn finds_the_repo_of_a_subdirectory_with_its_top_level_name_and_remote() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join("app"), Some("git@github.com:acme/app.git"));
        fs::create_dir(top_level.join("src")).unwrap();
        let link = dir.path().join("link");
        symlink(top_level.join("src"), &link).unwrap();

        let found = find(link.to_str().unwrap()).await.unwrap().unwrap();

        assert_eq!(
            (found.name.as_str(), Path::new(&found.path), found.remote),
            (
                "app",
                top_level.as_path(),
                Some("github.com/acme/app".to_owned())
            )
        );
    }

    #[tokio::test]
    async fn finds_no_repo_for_a_relative_path_or_one_outside_a_working_tree() {
        let dir = TempDir::new().unwrap();
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();

        let relative = find("app").await.unwrap();
        let outside = find(notes.to_str().unwrap()).await.unwrap();

        assert_eq!(relative, Err(NotFound::PathNotAbsolute));
        assert_eq!(outside, Err(NotFound::NotInWorkTree));
    }

    #[tokio::test]
    async fn the_remote_is_origin_rewritten_by_insteadof() {
        let dir = TempDir::new().unwrap();
        let top_level = repo(&dir.path().join("app"), Some("gh:acme/app"));
        git(&[
            "-C",
            top_level.to_str().unwrap(),
            "config",
            "url.git@github.com:.insteadOf",
            "gh:",
        ]);

        assert_eq!(
            remote(&top_level).await.unwrap().as_deref(),
            Some("github.com/acme/app")
        );
    }

    #[tokio::test]
    async fn a_repo_without_origin_or_with_a_local_one_has_no_remote() {
        let dir = TempDir::new().unwrap();
        let none = repo(&dir.path().join("none"), None);
        let upstream = repo(&dir.path().join("upstream"), None);
        git(&[
            "-C",
            upstream.to_str().unwrap(),
            "remote",
            "add",
            "upstream",
            "git@github.com:acme/app.git",
        ]);
        let local = repo(&dir.path().join("local"), Some("/srv/git/app.git"));

        for top_level in [none, upstream, local] {
            assert_eq!(remote(&top_level).await.unwrap(), None, "{top_level:?}");
        }
    }

    #[tokio::test]
    async fn a_failure_to_read_the_origin_names_the_repo() {
        let dir = TempDir::new().unwrap();
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();

        let error = remote(&notes).await.unwrap_err();

        assert!(
            error
                .to_string()
                .starts_with(&format!("cannot read the origin of {}: ", notes.display())),
            "{error}"
        );
    }

    #[tokio::test]
    async fn fills_in_the_remotes_of_older_repos_but_not_a_taken_one_or_one_that_is_gone() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let ssh = "git@github.com:acme/app.git";
        let older = repo(&dir.path().join("app"), Some(ssh));
        let second = repo(&dir.path().join("app-2"), Some(ssh));
        let gone = dir.path().join("gone");
        let local = repo(&dir.path().join("local"), None);
        for (name, path) in [
            ("app", older.as_path()),
            ("app-2", second.as_path()),
            ("gone", gone.as_path()),
            ("local", local.as_path()),
        ] {
            node.store
                .add_project(node.id, name, Some(new_repo(name, path.to_str().unwrap())))
                .await
                .unwrap()
                .unwrap();
        }

        fill_remotes(&node.store, node.id).await.unwrap();

        let remotes: Vec<(String, Option<String>)> = node
            .store
            .projects(node.id)
            .await
            .unwrap()
            .into_iter()
            .map(|project| (project.name, project.repos[0].remote.clone()))
            .collect();
        assert_eq!(
            remotes,
            [
                ("app".to_owned(), Some("github.com/acme/app".to_owned())),
                ("app-2".to_owned(), None),
                ("gone".to_owned(), None),
                ("local".to_owned(), None),
            ]
        );
    }
}
