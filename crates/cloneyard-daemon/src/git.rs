//! Git in the user's repos. A failure has git's own words, and these are in the user's language, so only the exit code tells a "no" from one.

use std::ffi::OsStr;
use std::path::Path;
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
    use tempfile::TempDir;

    use super::run;
    use crate::repo::tests::repo;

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
