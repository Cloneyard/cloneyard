//! A description of a git repo read from its last commit and its history, without running anything from the repo.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use cloneyard_api::repo::{Capped, Ci, History, ScanResult};

use crate::files::Files;
use crate::git::Git;

mod ci;
mod code;
mod commands;
mod docs;
mod files;
mod git;
mod licence;
mod stack;
pub mod text;

/// The repo's last commit lacks some of its files, as a partial clone without them does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesMissing;

/// Scans the repo that holds `path` at its `HEAD`, through git with fetching, hooks and `core.fsmonitor` off; the working tree is never read.
///
/// The scan's `remote` is left out, for the caller to fill in.
///
/// # Errors
///
/// When git can't be run or fails, as it does outside a git repo.
pub fn scan(path: &Path) -> anyhow::Result<Result<ScanResult, FilesMissing>> {
    let git = Git::open(path)?;
    let branch = git.branch()?;
    let mut scan = ScanResult {
        at: now(),
        remote: None,
        head: None,
        branch,
        history: History::default(),
        stack: Capped::default(),
        commands: Capped::default(),
        ci: Ci::default(),
        code: Capped::default(),
        licence: None,
        docs: Capped::default(),
        agent_files: Vec::new(),
    };
    let Some(head) = git.head()? else {
        return Ok(Ok(scan));
    };
    if git.lacks_files()? {
        return Ok(Err(FilesMissing));
    }
    scan.head = Some(head);
    scan.history = git.history()?;
    let mut files = Files::new(git.tree()?, git.blobs()?);
    scan.agent_files = agent_files(&files);
    scan.stack = stack::stack(&mut files)?;
    scan.commands = commands::commands(&mut files)?;
    scan.ci = ci::ci(&mut files)?;
    scan.code = code::code(&mut files)?;
    scan.licence = licence::licence(&mut files)?;
    scan.docs = docs::docs(&mut files)?;
    Ok(Ok(scan))
}

/// The first `cap` of `items`, with how many more there are.
pub(crate) fn capped<T>(mut items: Vec<T>, cap: usize) -> Capped<T> {
    let more = items.len().saturating_sub(cap) as u64;
    items.truncate(cap);
    Capped { items, more }
}

/// `line` cut to `chars` characters, the last of them `…` when anything was cut.
pub(crate) fn cut(line: &str, chars: usize) -> String {
    if line.chars().count() <= chars {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(chars - 1).collect();
    cut.push('…');
    cut
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

fn agent_files(files: &Files<'_>) -> Vec<String> {
    let mut found: Vec<String> = ["CLAUDE.md", "AGENTS.md"]
        .into_iter()
        .filter(|path| files.has(path))
        .map(str::to_owned)
        .collect();
    if files.has_dir(".claude") {
        found.push(".claude/".to_owned());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::agent_files;
    use crate::files::tests::files;

    #[test]
    fn the_agent_files_are_those_at_the_top_level() {
        let files = files(&[
            ("AGENTS.md", ""),
            (".claude/settings.json", "{}"),
            ("docs/CLAUDE.md", ""),
        ]);

        assert_eq!(agent_files(&files), ["AGENTS.md", ".claude/"]);
    }
}
