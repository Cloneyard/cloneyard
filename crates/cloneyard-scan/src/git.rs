use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};

use anyhow::{Context as _, bail};
use cloneyard_api::repo::History;

use crate::files::{Entry, Read};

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
                let mut meta = meta.split_whitespace();
                let (Some(mode), Some(_), Some(id), Some(size)) =
                    (meta.next(), meta.next(), meta.next(), meta.next())
                else {
                    bail!("invalid entry of git ls-tree: {text:?}");
                };
                Ok(Entry {
                    path: path.to_owned(),
                    id: id.to_owned(),
                    size: size.parse().ok(),
                    // A symlink's content is its target, and a submodule is a commit of another repo.
                    regular: mode == "100644" || mode == "100755",
                })
            })
            .collect()
    }

    /// One `git cat-file --batch` that gives objects one at a time.
    pub(crate) fn blobs(&self) -> anyhow::Result<Blobs> {
        let mut child = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("cannot run git in {}", self.dir.display()))?;
        let stdin = child.stdin.take().context("git cat-file has no stdin")?;
        let stdout = child.stdout.take().context("git cat-file has no stdout")?;
        Ok(Blobs {
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            child,
        })
    }
}

fn line(output: &[u8]) -> String {
    String::from_utf8_lossy(output).trim_end().to_owned()
}

/// A running `git cat-file --batch`.
pub(crate) struct Blobs {
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    child: Child,
}

impl Read for Blobs {
    fn read(&mut self, id: &str) -> anyhow::Result<Vec<u8>> {
        let stdin = self.stdin.as_mut().context("git cat-file has ended")?;
        writeln!(stdin, "{id}")
            .and_then(|()| stdin.flush())
            .context("cannot write to git cat-file")?;
        let mut header = String::new();
        self.stdout
            .read_line(&mut header)
            .context("cannot read from git cat-file")?;
        let size: usize = header
            .trim_end()
            .rsplit(' ')
            .next()
            .and_then(|size| size.parse().ok())
            .with_context(|| format!("cannot read object {id}: {}", header.trim_end()))?;
        let mut content = vec![0; size + 1];
        self.stdout
            .read_exact(&mut content)
            .context("cannot read from git cat-file")?;
        content.pop();
        Ok(content)
    }
}

impl Drop for Blobs {
    // Closing its stdin ends git cat-file.
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.wait();
    }
}
