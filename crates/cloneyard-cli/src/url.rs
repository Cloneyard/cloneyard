use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, bail};
use cloneyard_api::project::Project;
use cloneyard_api::repo::normalize;

/// `target` when git would take it for a URL: one with `://`, or a `:` before any `/`.
pub(crate) fn of(target: &Path) -> Option<&str> {
    let target = target.to_str()?;
    let (before, _) = target.split_once(':')?;
    (target.contains("://") || !before.contains('/')).then_some(target)
}

/// Where `url` is cloned: `directory` when given, or else the directory `git clone` would make for it here.
pub(crate) fn destination(url: &str, directory: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    match directory {
        Some(directory) => Ok(directory),
        None => guessed(url)
            .map(PathBuf::from)
            .with_context(|| format!("cannot tell a directory from {url}; give one")),
    }
}

/// The name `git clone` gives the directory of `url`: the URL without a trailing `/`, `/.git` and `.git`, after its last `/` or `:`; `None` when that leaves a host and no path.
fn guessed(url: &str) -> Option<&str> {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix("/.git").unwrap_or(url);
    let url = url.strip_suffix(".git").unwrap_or(url);
    if let Some((_, rest)) = url.split_once("://")
        && !rest.contains('/')
    {
        return None;
    }
    let (_, name) = url.rsplit_once(['/', ':'])?;
    (!matches!(name, "" | "." | "..")).then_some(name)
}

/// The remote of `url` as a repo cloned from it will have it: with `insteadOf` applied, in [`normalize`]d form, or `None` for a local URL.
pub(crate) fn remote(url: &str) -> anyhow::Result<Option<String>> {
    let output = Command::new("git")
        .args(["ls-remote", "--get-url", "--", url])
        .output()
        .context("cannot run git")?;
    if !output.status.success() {
        bail!(
            "cannot read the URL of {url}: git ls-remote {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    let resolved = String::from_utf8_lossy(&output.stdout);
    Ok(normalize(resolved.trim_end()))
}

/// The project and repo in `projects` that have `remote` already.
pub(crate) fn owner<'a>(projects: &'a [Project], remote: &str) -> Option<(&'a str, &'a str)> {
    projects.iter().find_map(|project| {
        project
            .repos
            .iter()
            .find(|repo| repo.remote.as_deref() == Some(remote))
            .map(|repo| (project.name.as_str(), repo.name.as_str()))
    })
}

/// Clones `url` into `directory` with your git, its config and credentials, on this terminal; Ctrl+C ends git, which removes what it cloned, and `cy` with it.
pub(crate) fn clone(url: &str, directory: &Path) -> anyhow::Result<()> {
    // No SIGINT handler: tokio's would outlive the clone and swallow Ctrl+C at the questions.
    let status = Command::new("git")
        .args(["clone", "--", url])
        .arg(directory)
        .status()
        .context("cannot run git")?;
    if !status.success() {
        bail!("cannot clone {url}: git clone {status}");
    }
    Ok(())
}

/// The name of the last part of `directory`, which a repo cloned there is named after, if it has one.
pub(crate) fn last_name(directory: &Path) -> Option<String> {
    let absolute = std::path::absolute(directory).ok()?;
    Some(absolute.file_name()?.to_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{guessed, of};

    #[test]
    fn a_target_is_a_url_as_git_reads_one() {
        let targets = [
            "https://github.com/Cloneyard/cloneyard",
            "git@github.com:Cloneyard/cloneyard.git",
            "file:///srv/git/app",
            "github.com:acme/app",
            "/code/app",
            "./a:b",
            "app",
        ];

        assert_eq!(
            targets.map(|target| of(Path::new(target)).is_some()),
            [true, true, true, true, false, false, false]
        );
    }

    #[test]
    fn the_directory_of_a_url_is_the_one_git_makes() {
        let urls = [
            "git@github.com:acme/crm-backend.git",
            "git@github.com:acme/crm-backend",
            "https://github.com/acme/crm-backend",
            "https://github.com/acme/crm-backend.git/",
            "https://github.com/acme/crm-backend/.git",
            "ssh://git@gitlab.example.com:2222/crm/Backend.git",
            "git@github.com:/fkrzski/robots-txt.git",
            "git@host:~/proj.git",
            "github.com:acme/my%20app.git",
            "https://github.com/acme/app.bundle",
            "file:///srv/git/app.git",
        ];

        assert_eq!(
            urls.map(guessed),
            [
                Some("crm-backend"),
                Some("crm-backend"),
                Some("crm-backend"),
                Some("crm-backend"),
                Some("crm-backend"),
                Some("Backend"),
                Some("robots-txt"),
                Some("proj"),
                Some("my%20app"),
                Some("app.bundle"),
                Some("app"),
            ]
        );
    }

    #[test]
    fn a_url_of_a_host_alone_gives_no_directory() {
        let urls = [
            "https://example.com",
            "https://user:tok@example.com",
            "https://example.com:8443/",
            "git@example.com:",
        ];

        assert_eq!(urls.map(guessed), [None, None, None, None]);
    }
}
