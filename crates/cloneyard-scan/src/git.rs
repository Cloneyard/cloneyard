use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context as _, bail};
use cloneyard_api::repo::History;

use crate::files::Entry;

/// A repo's git directory, which every command reads with fetching, hooks and `core.fsmonitor` off.
pub(crate) struct Git {
    dir: PathBuf,
}

/// `git` with nothing the repo's config could make it run or fetch.
fn git() -> Command {
    let mut git = Command::new("git");
    git.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .env("GIT_NO_LAZY_FETCH", "1")
    // Older git has no GIT_NO_LAZY_FETCH, and an empty list allows no protocol at all.
    .env("GIT_ALLOW_PROTOCOL", "")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null());
    git
}

impl Git {
    /// The git directory of the repo that holds `path`.
    pub(crate) fn open(path: &Path) -> anyhow::Result<Self> {
        let output = git()
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .with_context(|| format!("cannot run git in {}", path.display()))?;
        if !output.status.success() {
            bail!(
                "cannot find the git directory of {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim_end()
            );
        }
        let printed = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
        Ok(Self {
            dir: PathBuf::from(OsStr::from_bytes(printed)),
        })
    }

    fn command(&self) -> Command {
        let mut git = git();
        git.arg("--git-dir").arg(&self.dir);
        git
    }

    fn output(&self, args: &[&str]) -> anyhow::Result<Output> {
        self.command()
            .args(args)
            .output()
            .with_context(|| format!("cannot run git in {}", self.dir.display()))
    }

    /// The output of a command that must succeed.
    fn run(&self, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        let output = self.output(args)?;
        if !output.status.success() {
            bail!(
                "git {} failed in {}: {}",
                args.join(" "),
                self.dir.display(),
                String::from_utf8_lossy(&output.stderr).trim_end()
            );
        }
        Ok(output.stdout)
    }

    /// The output of a command that exits with 1 when there is nothing to print.
    fn optional(&self, args: &[&str]) -> anyhow::Result<Option<String>> {
        let output = self.output(args)?;
        match output.status.code() {
            Some(0) => Ok(Some(line(&output.stdout))),
            Some(1) => Ok(None),
            _ => bail!(
                "git {} failed in {}: {}",
                args.join(" "),
                self.dir.display(),
                String::from_utf8_lossy(&output.stderr).trim_end()
            ),
        }
    }

    /// The id of the commit at `HEAD`, or `None` when the repo has no commit.
    pub(crate) fn head(&self) -> anyhow::Result<Option<String>> {
        self.optional(&["rev-parse", "--verify", "-q", "HEAD"])
    }

    /// The branch `HEAD` is on, or `None` when it is detached.
    pub(crate) fn branch(&self) -> anyhow::Result<Option<String>> {
        self.optional(&["symbolic-ref", "-q", "--short", "HEAD"])
    }

    /// Whether an object of `HEAD`'s tree is missing, as in a partial clone without them.
    pub(crate) fn lacks_files(&self) -> anyhow::Result<bool> {
        let listed = self.run(&[
            "rev-list",
            "--objects",
            "--no-walk",
            "--missing=print",
            "HEAD",
        ])?;
        Ok(listed
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(b"?")))
    }

    pub(crate) fn history(&self) -> anyhow::Result<History> {
        let shallow = line(&self.run(&["rev-parse", "--is-shallow-repository"])?) == "true";
        let listed = self.run(&["rev-list", "--format=%at%x09%ae", "HEAD"])?;
        let listed = String::from_utf8_lossy(&listed);
        let mut history = History {
            shallow,
            ..History::default()
        };
        let mut authors = HashSet::new();
        for line in listed.lines().filter(|line| !line.starts_with("commit ")) {
            let (at, email) = line.split_once('\t').unwrap_or((line, ""));
            history.commits += 1;
            if let Ok(seconds) = at.parse::<i64>() {
                let at = seconds.saturating_mul(1000);
                history.first_commit_at =
                    Some(history.first_commit_at.map_or(at, |first| first.min(at)));
            }
            authors.insert(email.to_lowercase());
        }
        history.authors = authors.len() as u64;
        Ok(history)
    }

    /// Every entry of `HEAD`'s tree, its subtrees' too.
    pub(crate) fn tree(&self) -> anyhow::Result<Vec<Entry>> {
        let listed = self.run(&["ls-tree", "-r", "-l", "-z", "HEAD"])?;
        listed
            .split(|&byte| byte == 0)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                let text = String::from_utf8_lossy(entry);
                let (meta, path) = text
                    .split_once('\t')
                    .with_context(|| format!("invalid entry of git ls-tree: {text:?}"))?;
                if meta.split_whitespace().count() != 4 {
                    bail!("invalid entry of git ls-tree: {text:?}");
                }
                Ok(Entry {
                    path: path.to_owned(),
                })
            })
            .collect()
    }
}

fn line(output: &[u8]) -> String {
    String::from_utf8_lossy(output).trim_end().to_owned()
}
