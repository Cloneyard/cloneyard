use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, bail};
use cloneyard_api::project::Repo;
use cloneyard_api::repo::{AddError, AddParams, ScanError, ScanParams, ScanResult};
use cloneyard_store::{NewRepo, Store};
use tokio::process::Command;
use ulid::Ulid;

use crate::node::Node;

/// Adds the repo whose working tree holds the path to the project, at its top level with symlinks resolved.
pub(crate) async fn add(node: &Node, params: AddParams) -> anyhow::Result<Result<Repo, AddError>> {
    let AddParams {
        project,
        path,
        name,
    } = params;
    let repo = match find(&path).await? {
        Ok(repo) => repo,
        Err(NotFound::PathNotAbsolute) => return Ok(Err(AddError::PathNotAbsolute { path })),
        Err(NotFound::NotInWorkTree) => return Ok(Err(AddError::NotInWorkTree { path })),
    };
    let repo = NewRepo {
        name: name.unwrap_or(repo.name),
        ..repo
    };
    node.store.add_repo(node.id, &project, repo).await
}

/// Scans the repo whose working tree holds the path and keeps the scan, as `Store::keep_scan` decides, with the remote of the path's `origin`.
pub(crate) async fn scan(
    node: &Node,
    params: ScanParams,
) -> anyhow::Result<Result<ScanResult, ScanError>> {
    let ScanParams { path } = params;
    let repo = match find(&path).await? {
        Ok(repo) => repo,
        Err(NotFound::PathNotAbsolute) => return Ok(Err(ScanError::PathNotAbsolute { path })),
        Err(NotFound::NotInWorkTree) => return Ok(Err(ScanError::NotInWorkTree { path })),
    };
    let top_level = PathBuf::from(&repo.path);
    let scanned = tokio::task::spawn_blocking(move || cloneyard_scan::scan(&top_level))
        .await
        .context("the scan stopped")??;
    let Ok(scan) = scanned else {
        return Ok(Err(ScanError::FilesMissing { path }));
    };
    node.store
        .keep_scan(node.id, &repo.path, repo.remote, scan)
        .await
        .map(Ok)
}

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

    use cloneyard_api::project::{self, List, Project};
    use cloneyard_api::repo::{Add, AddError, AddParams, Scan, ScanError, ScanParams};
    use cloneyard_rpc::ClientError;

    use super::{NotFound, fill_remotes, find, normalize, remote};
    use crate::router::tests::{TestClient, connect, new_repo, open_node};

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

    fn params(project: &str, path: &Path, name: Option<&str>) -> AddParams {
        AddParams {
            project: project.to_owned(),
            path: path.to_str().unwrap().to_owned(),
            name: name.map(str::to_owned),
        }
    }

    async fn crm(dir: &TempDir) -> (TestClient, Project) {
        let mut client = connect(open_node(dir).await);
        let crm = client
            .request::<project::Add>(project::AddParams {
                path: None,
                name: Some("crm".to_owned()),
            })
            .await
            .unwrap();
        (client, crm)
    }

    async fn error_of(client: &mut TestClient, params: AddParams) -> AddError {
        match client.request::<Add>(params).await {
            Err(ClientError::Method(error)) => error,
            other => panic!("expected an error of repo.add, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn adds_the_repos_of_paths_to_a_project_named_as_asked_or_after_their_directories() {
        let dir = TempDir::new().unwrap();
        let backend = repo(
            &dir.path().join("crm-backend"),
            Some("git@github.com:acme/crm-backend.git"),
        );
        let frontend = repo(&dir.path().join("crm-frontend"), None);
        fs::create_dir(frontend.join("src")).unwrap();
        let (mut client, crm) = crm(&dir).await;

        let added_backend = client
            .request::<Add>(params("crm", &backend, Some("api")))
            .await
            .unwrap();
        let added_frontend = client
            .request::<Add>(params("crm", &frontend.join("src"), None))
            .await
            .unwrap();

        let listed = client.request::<List>(()).await.unwrap().projects;
        assert_eq!(
            (added_backend.name.as_str(), added_backend.remote.as_deref()),
            ("api", Some("github.com/acme/crm-backend"))
        );
        assert_eq!(
            (
                added_frontend.name.as_str(),
                Path::new(&added_frontend.path)
            ),
            ("crm-frontend", frontend.as_path())
        );
        assert_eq!(
            listed,
            [Project {
                repos: vec![added_backend, added_frontend],
                ..crm
            }]
        );
    }

    #[tokio::test]
    async fn refuses_a_path_that_gives_no_repo_and_names_what_is_taken() {
        let dir = TempDir::new().unwrap();
        let ssh = "git@github.com:acme/crm-backend.git";
        let backend = repo(&dir.path().join("crm-backend"), Some(ssh));
        let second = repo(
            &dir.path().join("work").join("crm-backend"),
            Some("https://github.com/acme/crm-backend"),
        );
        let other = repo(&dir.path().join("other").join("crm-backend"), None);
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();
        let (mut client, _) = crm(&dir).await;
        client
            .request::<Add>(params("crm", &backend, None))
            .await
            .unwrap();

        let mut errors = Vec::new();
        for params in [
            params("web", &other, None),
            params("crm", Path::new("crm-backend"), None),
            params("crm", &notes, None),
            params("crm", &backend.join("."), Some("again")),
            params("crm", &second, Some("again")),
            params("crm", &other, None),
        ] {
            errors.push(error_of(&mut client, params).await);
        }

        let path = |path: &Path| path.to_str().unwrap().to_owned();
        assert_eq!(
            errors,
            [
                AddError::UnknownProject {
                    name: "web".to_owned()
                },
                AddError::PathNotAbsolute {
                    path: "crm-backend".to_owned()
                },
                AddError::NotInWorkTree { path: path(&notes) },
                AddError::RepoTaken {
                    path: path(&backend),
                    project: "crm".to_owned()
                },
                AddError::RemoteTaken {
                    remote: "github.com/acme/crm-backend".to_owned(),
                    project: "crm".to_owned(),
                    repo: "crm-backend".to_owned()
                },
                AddError::NameTaken {
                    project: "crm".to_owned(),
                    name: "crm-backend".to_owned()
                },
            ]
        );
    }

    /// Commits `files` to the repo at `path` with a fixed author and no config but the repo's own.
    pub(crate) fn commit(path: &Path, files: &[(&str, &str)]) {
        for (file, content) in files {
            fs::write(path.join(file), content).unwrap();
        }
        for args in [
            &["add", "--all"][..],
            &["commit", "--quiet", "--allow-empty", "-m", "first"],
        ] {
            let status = Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Ada")
                .env("GIT_AUTHOR_EMAIL", "ada@example.com")
                .env("GIT_COMMITTER_NAME", "Ada")
                .env("GIT_COMMITTER_EMAIL", "ada@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
    }

    fn scan_params(path: &Path) -> ScanParams {
        ScanParams {
            path: path.to_str().unwrap().to_owned(),
        }
    }

    #[tokio::test]
    async fn scans_a_repo_in_a_project_and_keeps_the_scan_with_it_or_under_its_remote() {
        let dir = TempDir::new().unwrap();
        let local = repo(&dir.path().join("local"), None);
        commit(&local, &[("CLAUDE.md", "# Local\n")]);
        let app = repo(&dir.path().join("app"), Some("git@github.com:acme/app.git"));
        commit(&app, &[("Cargo.toml", "[package]\nedition = \"2024\"\n")]);
        fs::create_dir(app.join("src")).unwrap();
        let (mut client, _) = crm(&dir).await;
        let mut repos = Vec::new();
        for path in [&local, &app] {
            repos.push(
                client
                    .request::<Add>(params("crm", path, None))
                    .await
                    .unwrap(),
            );
        }

        let local_scan = client.request::<Scan>(scan_params(&local)).await.unwrap();
        let app_scan = client
            .request::<Scan>(scan_params(&app.join("src")))
            .await
            .unwrap();

        let node = open_node(&dir).await;
        assert_eq!(
            (
                local_scan.remote.as_deref(),
                local_scan.agent_files.as_slice()
            ),
            (None, ["CLAUDE.md".to_owned()].as_slice())
        );
        assert_eq!(app_scan.remote.as_deref(), Some("github.com/acme/app"));
        assert_eq!(app_scan.stack.items[0].language, "Rust");
        assert_eq!(
            node.store.last_scan(&repos[0]).await.unwrap(),
            Some(local_scan)
        );
        assert_eq!(
            node.store.last_scan(&repos[1]).await.unwrap(),
            Some(app_scan)
        );
    }

    #[tokio::test]
    async fn keeps_the_scan_of_a_path_in_no_project_under_its_origin_and_of_one_without_nowhere() {
        let dir = TempDir::new().unwrap();
        let tool = repo(
            &dir.path().join("tool"),
            Some("https://github.com/acme/tool"),
        );
        commit(&tool, &[]);
        let notes = repo(&dir.path().join("notes"), None);
        commit(&notes, &[]);
        let mut client = connect(open_node(&dir).await);

        let tool_scan = client.request::<Scan>(scan_params(&tool)).await.unwrap();
        let notes_scan = client.request::<Scan>(scan_params(&notes)).await.unwrap();

        assert_eq!(tool_scan.remote.as_deref(), Some("github.com/acme/tool"));
        assert_eq!(notes_scan.remote, None);
        let node = open_node(&dir).await;
        let later = project::Repo {
            id: ulid::Ulid::generate(),
            name: "tool".to_owned(),
            path: tool.to_str().unwrap().to_owned(),
            remote: Some("github.com/acme/tool".to_owned()),
        };
        assert_eq!(node.store.last_scan(&later).await.unwrap(), Some(tool_scan));
    }

    #[tokio::test]
    async fn refuses_a_path_that_gives_no_repo_or_a_partial_clone_without_its_files() {
        let dir = TempDir::new().unwrap();
        let origin = repo(&dir.path().join("origin"), None);
        commit(&origin, &[("README.md", "# App\n")]);
        git(&[
            "-C",
            origin.to_str().unwrap(),
            "config",
            "uploadpack.allowFilter",
            "true",
        ]);
        let partial = dir.path().join("partial");
        git(&[
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--no-checkout",
            &format!("file://{}", origin.display()),
            partial.to_str().unwrap(),
        ]);
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();
        let mut client = connect(open_node(&dir).await);

        let mut errors = Vec::new();
        for path in [Path::new("app"), &notes, &partial] {
            match client.request::<Scan>(scan_params(path)).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of repo.scan, got {other:?}"),
            }
        }

        let path = |path: &Path| path.to_str().unwrap().to_owned();
        assert_eq!(
            errors,
            [
                ScanError::PathNotAbsolute {
                    path: "app".to_owned()
                },
                ScanError::NotInWorkTree { path: path(&notes) },
                ScanError::FilesMissing {
                    path: path(&partial)
                },
            ]
        );
    }
}
