//! Git in the user's repos. A failure has git's own words, and these are in the user's language, so only the exit code tells a "no" from one.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::iter;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use anyhow::{Context as _, bail};
use tokio::process::Command;

/// What git prints in `dir`, without its last newline.
pub(crate) async fn run(dir: &Path, args: &[impl AsRef<OsStr>]) -> anyhow::Result<Vec<u8>> {
    printed(output(dir, args).await?)
}

/// What git prints in `dir`, without its last newline, or `None` when it exits with `no`, its code for having nothing to print.
pub(crate) async fn find(
    dir: &Path,
    args: &[impl AsRef<OsStr>],
    no: i32,
) -> anyhow::Result<Option<Vec<u8>>> {
    let output = output(dir, args).await?;
    if output.status.code() == Some(no) {
        return Ok(None);
    }
    printed(output).map(Some)
}

/// The top level of the working tree that holds `path`, with symlinks resolved, or `None` when no working tree does.
pub(crate) async fn top_level(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    let dir = resolve(path).await?;
    let unreadable = || format!("cannot read the repo at {}", path.display());
    let output = output(&dir, &["rev-parse", "--show-toplevel"])
        .await
        .with_context(unreadable)?;
    match printed(output) {
        Ok(top_level) => resolve(Path::new(OsStr::from_bytes(&top_level)))
            .await
            .map(Some),
        // git has the same exit code for a repo that it can't read and for none.
        Err(_) if !has_repo(&dir, &ceilings()) => Ok(None),
        Err(error) => Err(error).with_context(unreadable),
    }
}

async fn resolve(path: &Path) -> anyhow::Result<PathBuf> {
    tokio::fs::canonicalize(path)
        .await
        .with_context(|| format!("cannot resolve {}", path.display()))
}

/// The directories above which git looks for no repo, unless it starts in one of them.
fn ceilings() -> Vec<PathBuf> {
    let ceilings = env::var_os("GIT_CEILING_DIRECTORIES").unwrap_or_default();
    env::split_paths(&ceilings)
        .filter_map(|ceiling| fs::canonicalize(ceiling).ok())
        .collect()
}

/// Whether there is a `.git` where git looks for one from `dir`: in it and in those above it, below any of `ceilings`.
fn has_repo(dir: &Path, ceilings: &[PathBuf]) -> bool {
    let above = dir
        .ancestors()
        .skip(1)
        .take_while(|dir| !ceilings.iter().any(|ceiling| ceiling == dir));
    iter::once(dir)
        .chain(above)
        .any(|dir| dir.join(".git").symlink_metadata().is_ok())
}

async fn output(dir: &Path, args: &[impl AsRef<OsStr>]) -> anyhow::Result<Output> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .context("cannot run git")
}

/// What a git that succeeded printed, without its last newline, or what one that failed said.
fn printed(output: Output) -> anyhow::Result<Vec<u8>> {
    if !output.status.success() {
        match String::from_utf8_lossy(&output.stderr).trim() {
            "" => bail!("git failed ({})", output.status),
            said => bail!("{said}"),
        }
    }
    let mut printed = output.stdout;
    printed.pop_if(|last| *last == b'\n');
    Ok(printed)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{has_repo, run, top_level};
    use crate::repo::tests::{break_config, repo};

    #[tokio::test]
    async fn a_repo_that_git_cannot_read_fails_with_what_git_says_and_a_path_in_none_does_not() {
        let dir = TempDir::new().unwrap();
        let app = repo(&dir.path().join("app"), None);
        let src = app.join("src");
        fs::create_dir(&src).unwrap();
        break_config(&app);
        let lost = dir.path().join("lost");
        fs::create_dir(&lost).unwrap();
        fs::write(lost.join(".git"), "gitdir: /nonexistent/app\n").unwrap();
        let notes = dir.path().join("notes");
        fs::create_dir(&notes).unwrap();

        let outside = top_level(&notes).await.unwrap();

        assert_eq!(outside, None);
        for (path, named) in [
            (&app, ".git/config"),
            (&src, ".git/config"),
            (&lost, "/nonexistent/app"),
        ] {
            let error = format!("{:#}", top_level(path).await.unwrap_err());
            let start = format!("cannot read the repo at {}: fatal: ", path.display());
            assert!(
                error.starts_with(&start) && error.contains(named),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn a_path_that_is_missing_is_named() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");

        let error = top_level(&missing).await.unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot resolve {}: No such file or directory (os error 2)",
                missing.display()
            )
        );
    }

    #[test]
    fn a_repo_is_looked_for_below_the_ceilings_and_in_the_directory_itself() {
        let dir = TempDir::new().unwrap();
        let app = repo(&dir.path().join("app"), None);
        let (home, notes) = (app.join("home"), app.join("home/notes"));
        fs::create_dir_all(&notes).unwrap();

        let found = |dir: &Path, ceiling: &Path| has_repo(dir, &[ceiling.to_owned()]);

        assert!(found(&notes, dir.path()));
        assert!(!found(&notes, &home));
        assert!(!found(&notes, &app));
        assert!(found(&home, &home));
        assert!(found(&app, dir.path()));
    }

    #[tokio::test]
    async fn a_git_that_fails_without_a_word_is_named_with_its_exit_code() {
        let dir = TempDir::new().unwrap();
        let app = repo(&dir.path().join("app"), None);

        let error = run(&app, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .await
            .unwrap_err();

        assert_eq!(error.to_string(), "git failed (exit status: 1)");
    }
}
