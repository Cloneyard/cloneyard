//! Removing a clone: whether it has work that is nowhere else, and deleting its files; and deleting those of removed projects and repos.

use std::env;
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, bail};
use cloneyard_api::clone::{Clone, RemoveError, RemoveParams};
use cloneyard_sandbox::Policy;
use cloneyard_scan::text::plain;
use cloneyard_store::{Gone, Store};
use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, chmod, openat};
use rustix::io::Errno;
use rustix::process::Signal;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use ulid::Ulid;

use crate::node::Node;
use crate::{paths, process, sandbox};

/// How long each git may take.
const LIMIT: Duration = Duration::from_secs(60);

/// How many files a refusal names.
const NAMED: usize = 5;

/// How much of a file's name a refusal keeps, and of what git says on its stderr, in bytes.
const KEPT: usize = 1024;

/// What of the daemon's environment git gets in a checkout, whose git config can name programs to run.
const ENVIRONMENT: [&str; 3] = ["PATH", "HOME", "XDG_CONFIG_HOME"];

/// Removes a clone that has ended: marks it as removed and then deletes its files, so a daemon that is cut in between finishes at its next start; without `force` only when it has no work that is nowhere else.
pub(crate) async fn remove(
    node: &Node,
    params: RemoveParams,
) -> anyhow::Result<Result<(), RemoveError>> {
    let RemoveParams { handle, force } = params;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(RemoveError::UnknownClone { handle }));
    };
    let _exclusive = node.processes.exclusive(clone.id).await;
    let Some(clone) = node.store.clone_by_handle(node.id, handle).await? else {
        return Ok(Err(RemoveError::UnknownClone { handle }));
    };
    let not_ended = |state| Ok(Err(RemoveError::NotEnded { handle, state }));
    if !clone.state.ended() {
        return not_ended(clone.state);
    }
    let dir = paths::clone(&node.data_dir, clone.id);
    node.spools.take_rest(&node.store, clone.id, &dir).await;
    if !force {
        match unsaved(node, &clone, &dir).await {
            Ok(work) if work == Work::default() => {}
            Ok(Work {
                commits,
                files,
                names,
            }) => {
                return Ok(Err(RemoveError::Unsaved {
                    handle,
                    commits,
                    files,
                    names,
                }));
            }
            Err(error) => {
                return Ok(Err(RemoveError::Unchecked {
                    handle,
                    reason: plain(&format!("{error:#}")),
                }));
            }
        }
    }
    if let Err(state) = node.store.remove_clone(clone.id).await? {
        return not_ended(state);
    }
    tracing::info!(%handle, "removed a clone");
    let data_dir = node.data_dir.clone();
    tokio::task::spawn_blocking(move || delete(&data_dir, clone.id))
        .await?
        .with_context(|| {
            format!("clone {handle} is removed, but the next start of the daemon has to delete the rest of its files")
        })?;
    Ok(Ok(()))
}

/// Deletes the files that clones were shown of `gone`, which went with the removal of `what`.
pub(crate) async fn clear(node: &Node, gone: Gone, what: &str) -> anyhow::Result<()> {
    let data_dir = node.data_dir.clone();
    let mut failed = tokio::task::spawn_blocking(move || delete_shown(&data_dir, &gone)).await?;
    match failed.pop() {
        Some(error) => Err(error.context(format!(
            "{what} is removed, but the next start of the daemon has to delete the rest of its files"
        ))),
        None => Ok(()),
    }
}

/// Deletes what is left of the removed clones of node `node_id` and of the removed projects and repos, as after a daemon that was cut during a removal.
pub(crate) async fn finish(store: &Store, node_id: Ulid, data_dir: &Path) -> anyhow::Result<()> {
    let removed = store.removed_clones(node_id).await?;
    let gone = store.gone().await?;
    let data_dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        for clone in removed {
            if let Err(error) = delete(&data_dir, clone) {
                tracing::warn!(%clone, error = format!("{error:#}"), "cannot delete the rest of a removed clone");
            }
        }
        for error in delete_shown(&data_dir, &gone) {
            tracing::warn!(error = format!("{error:#}"), "cannot delete the rest of a removed project or repo");
        }
    })
    .await?;
    Ok(())
}

/// Deletes the directory and the briefing of clone `id`, when they are there.
fn delete(data_dir: &Path, id: Ulid) -> anyhow::Result<()> {
    let (dir, briefing) = (paths::clone(data_dir, id), paths::briefing(data_dir, id));
    gone_from(&dir, delete_dir(&dir))?;
    gone_from(&briefing, fs::remove_file(&briefing))
}

/// Deletes the files that clones were shown of `gone`, when they are there, and gives what could not be deleted.
fn delete_shown(data_dir: &Path, gone: &Gone) -> Vec<anyhow::Error> {
    let scans = gone.repos.iter().flat_map(|id| {
        let dir = paths::scan_dir(data_dir, *id);
        // Where earlier builds kept the scan.
        let file = dir.with_extension("txt");
        [
            gone_from(&dir, delete_dir(&dir)),
            gone_from(&file, fs::remove_file(&file)),
        ]
    });
    let decisions = gone.projects.iter().map(|id| {
        let dir = paths::decisions_dir(data_dir, *id);
        gone_from(&dir, delete_dir(&dir))
    });
    scans.chain(decisions).filter_map(Result::err).collect()
}

/// What `deleted` says of `path`, where nothing may have been.
fn gone_from(path: &Path, deleted: io::Result<()>) -> anyhow::Result<()> {
    match deleted {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("cannot delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn delete_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            make_writable(CWD, &CString::new(dir.as_os_str().as_bytes())?)?;
            fs::remove_dir_all(dir)
        }
        deleted => deleted,
    }
}

/// Lets the owner delete what is in directory `name` of `parent` and in the ones below it, without following a link, as a process that outlived the clone can put one there at any time.
fn make_writable(parent: impl AsFd, name: &CStr) -> io::Result<()> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let dir = match openat(
        parent,
        name,
        flags | OFlags::PATH | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Err(Errno::NOTDIR | Errno::LOOP | Errno::NOENT) => return Ok(()),
        dir => dir?,
    };
    // A descriptor that needs no permission to open can't be given to `fchmod`.
    chmod(format!("/proc/self/fd/{}", dir.as_raw_fd()), Mode::RWXU)?;
    let entries = openat(&dir, c".", flags | OFlags::RDONLY, Mode::empty())?;
    for entry in Dir::read_from(&entries)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(entry.file_type(), FileType::Directory | FileType::Unknown)
            && name != c"."
            && name != c".."
        {
            make_writable(&dir, name)?;
        }
    }
    Ok(())
}

/// The work in a checkout that is nowhere else.
#[derive(Debug, Default, PartialEq, Eq)]
struct Work {
    /// Those that neither the repo has nor a remote, as far as the checkout knows.
    commits: u64,
    /// How many files are changed or new, a new directory counting as one and ignored files not at all.
    files: u64,
    /// The first [`NAMED`] of those files.
    names: Vec<String>,
}

/// The work of `clone`, whose directory is `dir`, that would be lost with its checkout.
async fn unsaved(node: &Node, clone: &Clone, dir: &Path) -> anyhow::Result<Work> {
    let checkout = dir.join("checkout");
    // A clone whose start failed may have none.
    if fs::symlink_metadata(&checkout).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        return Ok(Work::default());
    }
    let repo = sandbox::repo_dir(node, clone).await?;
    let policy = if in_sandbox(cloneyard_sandbox::supported(), clone.unsandboxed)? {
        let objects = sandbox::objects_of(&repo).await?;
        Some(sandbox::around_checkout(node, dir, objects).await?)
    } else {
        None
    };
    look(&checkout, &tips(&repo).await?, policy.as_ref()).await
}

/// Whether git looks at a checkout in the sandbox, which it does without only where there is none and the clone, which wrote the checkout's git config, ran without one too.
fn in_sandbox(supported: bool, unsandboxed: bool) -> anyhow::Result<bool> {
    if !supported && !unsandboxed {
        bail!("this kernel has no Landlock, so git can't look at its checkout in the sandbox");
    }
    Ok(supported)
}

/// The commits that the refs of `repo` name, one a line.
async fn tips(repo: &Path) -> anyhow::Result<Vec<u8>> {
    let mut git = Command::new("git");
    git.arg("-C").arg(repo).args([
        "--git-dir",
        ".git",
        "rev-list",
        "--no-walk=unsorted",
        "--all",
    ]);
    git.env("LC_ALL", "C");
    let mut tips = Vec::new();
    run(git, &[], LIMIT, |chunk| tips.extend_from_slice(chunk))
        .await
        .with_context(|| format!("cannot list the refs of {}", repo.display()))?;
    Ok(tips)
}

/// The work in `checkout` that the commits `tips` of its repo don't have, as git says in the sandbox of `policy`, or without one.
async fn look(checkout: &Path, tips: &[u8], policy: Option<&Policy>) -> anyhow::Result<Work> {
    let git = |args: &[&str]| -> anyhow::Result<Command> {
        let mut git = Command::new("git");
        git.args(["-c", "core.fsmonitor=false"])
            .args(["--no-optional-locks", "--git-dir", ".git"])
            .args(args)
            .current_dir(checkout);
        let mut git = match policy {
            Some(policy) => sandbox::within(policy, &git).context("cannot run git")?,
            None => git,
        };
        git.env_clear().envs(
            ENVIRONMENT
                .into_iter()
                .filter_map(|name| Some((name, env::var_os(name)?))),
        );
        Ok(git)
    };
    let mut files = Files::default();
    let status = git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ])?;
    run(status, &[], LIMIT, |chunk| files.take(chunk)).await?;

    let known: Vec<u8> = tips
        .split_inclusive(|byte| *byte == b'\n')
        .flat_map(|tip| [b"^", tip].concat())
        .collect();
    let mut count = Vec::new();
    // With `--stdin` after `--not`, git counts commits that the repo has.
    let commits = git(&[
        "rev-list",
        "--count",
        "--ignore-missing",
        "--stdin",
        "--all",
        "--not",
        "--remotes",
    ])?;
    run(commits, &known, LIMIT, |chunk| {
        count.extend_from_slice(chunk);
    })
    .await?;
    let count = String::from_utf8_lossy(&count);
    let count = count.trim();
    Ok(Work {
        commits: count
            .parse()
            .with_context(|| format!("invalid count of commits {count:?}"))?,
        files: files.count,
        names: files.names,
    })
}

/// Counts the files in the output of `git status --porcelain -z`, which can have any length, as the clone made it.
#[derive(Default)]
struct Files {
    count: u64,
    names: Vec<String>,
    /// The line it is in, as far as its name is kept.
    line: Vec<u8>,
}

impl Files {
    fn take(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            let named = self.names.len() == NAMED;
            if byte == 0 {
                self.count += 1;
                if !named {
                    // Two letters say how it changed, and a space follows.
                    let name = self.line.get(3..).unwrap_or_default();
                    self.names.push(plain(&String::from_utf8_lossy(name)));
                }
                self.line.clear();
            } else if !named && self.line.len() < KEPT {
                self.line.push(byte);
            }
        }
    }
}

/// Runs `git` on `input`, gives what it prints to `take` as it comes, and fails with what it says when it fails; kills it and what it started after `limit`.
async fn run(
    mut git: Command,
    input: &[u8],
    limit: Duration,
    mut take: impl FnMut(&[u8]),
) -> anyhow::Result<()> {
    let mut child = git
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .context("cannot run git")?;
    let group = child.id().and_then(cloneyard_os::pid);
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let mut said = Vec::new();
    let ended = async {
        let write = async move {
            if let Some(mut stdin) = stdin {
                // A git that ends before it has read everything says why itself.
                let _ = stdin.write_all(input).await;
            }
        };
        let read = each_chunk(stdout, &mut take);
        let listen = each_chunk(stderr, |chunk| {
            said.extend_from_slice(chunk);
            said.drain(..said.len().saturating_sub(KEPT));
        });
        let ((), read, listened) = tokio::join!(write, read, listen);
        read.and(listened)?;
        child.wait().await
    };
    let Ok(ended) = tokio::time::timeout(limit, ended).await else {
        if let Some(group) = group {
            process::signal(group, Signal::KILL);
        }
        bail!("git took more than {} s", limit.as_secs());
    };
    let status = ended.context("cannot read what git says")?;
    if !status.success() {
        match process::last_line_of(&said) {
            Some(line) => bail!("git says {line}"),
            None => bail!("git failed ({status})"),
        }
    }
    Ok(())
}

async fn each_chunk(
    output: Option<impl AsyncRead + Unpin>,
    mut take: impl FnMut(&[u8]),
) -> io::Result<()> {
    let Some(mut output) = output else {
        return Ok(());
    };
    let mut chunk = vec![0; 16 * 1024];
    loop {
        match output.read(&mut chunk).await? {
            0 => return Ok(()),
            read => take(&chunk[..read]),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cloneyard_api::clone::{
        Clone, Events, EventsError, EventsParams, List, Remove, RemoveError, RemoveParams, State,
    };
    use cloneyard_api::project::{Project, Repo};
    use cloneyard_api::{project, repo};
    use cloneyard_rpc::ClientError;
    use tempfile::TempDir;

    use super::{Files, Work, in_sandbox, look, run, tips};
    use crate::node::Node;
    use crate::repo::tests::{commit, repo};
    use crate::router::tests::{connect, new_repo, open_node};
    use crate::spool::tests::add_clone;
    use crate::{paths, spool};

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A repo with a commit and a checkout of it on a branch of its own, as a clone gets.
    fn repo_and_checkout(dir: &TempDir) -> (PathBuf, PathBuf) {
        let app = repo(&dir.path().join("app"), None);
        commit(&app, &[(".gitignore", "target/\n"), ("README.md", "app\n")]);
        let checkout = checkout_of(&app, &dir.path().join("checkout"));
        (app, checkout)
    }

    fn checkout_of(app: &Path, checkout: &Path) -> PathBuf {
        let [from, to] = [app, checkout].map(|path| path.to_str().unwrap());
        git(app, &["clone", "--quiet", "--shared", from, to]);
        git(checkout, &["switch", "--quiet", "--create", "clone"]);
        checkout.to_owned()
    }

    async fn work(app: &Path, checkout: &Path) -> anyhow::Result<Work> {
        look(checkout, &tips(app).await?, None).await
    }

    fn commits(commits: u64) -> Work {
        Work {
            commits,
            ..Work::default()
        }
    }

    #[tokio::test]
    async fn a_checkout_has_no_work_of_its_own_also_once_its_repo_amended_or_fetched_its_commits() {
        let dir = TempDir::new().unwrap();
        let (app, checkout) = repo_and_checkout(&dir);
        fs::create_dir(checkout.join("target")).unwrap();
        fs::write(checkout.join("target/app"), "built").unwrap();
        let untouched = work(&app, &checkout).await.unwrap();

        git(&app, &["commit", "--quiet", "--amend", "-m", "amended"]);
        let amended = work(&app, &checkout).await.unwrap();
        commit(&checkout, &[("a.rs", "")]);
        let before = work(&app, &checkout).await.unwrap();
        let from = checkout.to_str().unwrap();
        git(&app, &["fetch", "--quiet", from, "clone:taken"]);
        let fetched = work(&app, &checkout).await.unwrap();

        assert_eq!(
            [untouched, amended, before, fetched],
            [commits(0), commits(0), commits(1), commits(0)]
        );
    }

    #[tokio::test]
    async fn a_checkout_of_a_repo_without_a_commit_has_no_work() {
        let dir = TempDir::new().unwrap();
        let app = repo(&dir.path().join("app"), None);
        let checkout = dir.path().join("checkout");
        let [from, to] = [&app, &checkout].map(|path| path.to_str().unwrap());
        git(&app, &["clone", "--quiet", "--shared", from, to]);

        assert_eq!(work(&app, &checkout).await.unwrap(), commits(0));
    }

    #[tokio::test]
    async fn a_pushed_commit_is_no_work_and_one_after_it_is() {
        let dir = TempDir::new().unwrap();
        let (app, checkout) = repo_and_checkout(&dir);
        let hub = dir.path().join("hub.git");
        let hub = hub.to_str().unwrap();
        git(&app, &["init", "--quiet", "--bare", hub]);
        commit(&checkout, &[("a.rs", "")]);
        git(&checkout, &["push", "--quiet", hub, "clone"]);
        let unknown = work(&app, &checkout).await.unwrap();

        git(&checkout, &["remote", "set-url", "origin", hub]);
        git(&checkout, &["push", "--quiet", "origin", "clone"]);
        let pushed = work(&app, &checkout).await.unwrap();
        commit(&checkout, &[("b.rs", "")]);
        let after = work(&app, &checkout).await.unwrap();

        assert_eq!(
            [unknown, pushed, after],
            [commits(1), commits(0), commits(1)]
        );
    }

    #[tokio::test]
    async fn commits_count_on_any_branch_a_detached_head_a_tag_or_the_stash() {
        for (what, expected) in [("branch", 1), ("detached", 1), ("tag", 1), ("stash", 2)] {
            let dir = TempDir::new().unwrap();
            let (app, checkout) = repo_and_checkout(&dir);
            if what == "stash" {
                fs::write(checkout.join("README.md"), "changed\n").unwrap();
                git(&checkout, &["stash", "--quiet"]);
            } else {
                git(&checkout, &["switch", "--quiet", "--detach"]);
                commit(&checkout, &[("a.rs", "")]);
            }
            if what == "branch" || what == "tag" {
                git(&checkout, &[what, "kept"]);
                git(&checkout, &["switch", "--quiet", "clone"]);
            }

            let found = work(&app, &checkout).await.unwrap();

            assert_eq!(found, commits(expected), "{what}");
        }
    }

    #[tokio::test]
    async fn changed_renamed_and_new_files_count_and_the_first_five_are_named_on_one_line() {
        let dir = TempDir::new().unwrap();
        let (app, checkout) = repo_and_checkout(&dir);
        git(&checkout, &["mv", "README.md", "READ.md"]);
        fs::write(checkout.join(".gitignore"), "target/\n*.log\n").unwrap();
        fs::write(checkout.join("build.log"), "").unwrap();
        for new in ["a\u{1b}[31m\nb", "c", "d"] {
            fs::write(checkout.join(new), "").unwrap();
        }
        fs::create_dir(checkout.join("new")).unwrap();
        for new in ["new/e", "new/f"] {
            fs::write(checkout.join(new), "").unwrap();
        }

        let found = work(&app, &checkout).await.unwrap();

        assert_eq!(
            found,
            Work {
                commits: 0,
                files: 7,
                names: [".gitignore", "READ.md", "README.md", "a [31m b", "c"]
                    .map(ToOwned::to_owned)
                    .to_vec(),
            }
        );
    }

    #[test]
    fn a_name_split_between_two_chunks_is_whole_and_one_without_an_end_is_not_kept() {
        let mut files = Files::default();

        for chunk in [" M src/", "a.rs\0?? b", ".rs\0?? "] {
            files.take(chunk.as_bytes());
        }
        files.take(&b"c".repeat(100_000));

        assert_eq!(
            (files.count, files.names),
            (2, vec!["src/a.rs".to_owned(), "b.rs".to_owned()])
        );
        assert!(files.line.len() <= super::KEPT);
    }

    #[tokio::test]
    async fn a_checkout_or_a_repo_that_git_cannot_read_fails_with_what_git_says() {
        let dir = TempDir::new().unwrap();
        let (app, checkout) = repo_and_checkout(&dir);
        fs::write(checkout.join(".git/config"), "[core\n").unwrap();
        let broken = work(&app, &checkout).await.unwrap_err();
        fs::remove_dir_all(checkout.join(".git")).unwrap();
        let without = work(&app, &checkout).await.unwrap_err();
        fs::remove_dir_all(app.join(".git")).unwrap();
        let no_repo = work(&app, &checkout).await.unwrap_err();

        assert_eq!(
            [broken, without, no_repo].map(|error| format!("{error:#}")),
            [
                "git says fatal: bad config line 1 in file .git/config".to_owned(),
                "git says fatal: not a git repository: '.git'".to_owned(),
                format!(
                    "cannot list the refs of {}: git says fatal: not a git repository: '.git'",
                    app.display()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_git_that_takes_too_long_is_killed_with_what_it_started() {
        let dir = TempDir::new().unwrap();
        let late = dir.path().join("late");
        let mut sh = tokio::process::Command::new("sh");
        sh.args(["-c", r#"(sleep 2; touch "$0") & wait"#])
            .arg(&late);
        let started = Instant::now();

        let error = run(sh, &[], Duration::from_secs(1), |_| {})
            .await
            .unwrap_err();

        assert_eq!(error.to_string(), "git took more than 1 s");
        assert!(started.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert!(!late.exists());
    }

    #[test]
    fn without_landlock_git_looks_only_at_the_checkout_of_a_clone_that_ran_unsandboxed() {
        let looks = [(true, false), (true, true), (false, true), (false, false)]
            .map(|(supported, unsandboxed)| in_sandbox(supported, unsandboxed).ok());

        assert_eq!(looks, [Some(true), Some(true), Some(false), None]);
    }

    /// A clone in `state` with a briefing, and its directory.
    async fn clone_in(node: &Node, dir: &TempDir, session: &str, state: State) -> (Clone, PathBuf) {
        let (clone, clone_dir) = add_clone(node, dir.path(), session).await;
        node.store
            .set_clone_state(clone.id, state, None)
            .await
            .unwrap();
        let briefing = paths::briefing(dir.path(), clone.id);
        fs::create_dir_all(briefing.parent().unwrap()).unwrap();
        fs::write(briefing, "").unwrap();
        (clone, clone_dir)
    }

    fn removal(clone: &Clone, force: bool) -> RemoveParams {
        RemoveParams {
            handle: clone.handle,
            force,
        }
    }

    #[tokio::test]
    async fn an_ended_clone_without_a_checkout_goes_with_its_files_and_another_one_keeps_its_own() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (removed, removed_dir) = clone_in(&node, &dir, "s1", State::Stopped).await;
        let (kept, kept_dir) = clone_in(&node, &dir, "s2", State::Done).await;
        let mut client = connect(node);

        client
            .request::<Remove>(removal(&removed, false))
            .await
            .unwrap();

        let listed = client.request::<List>(()).await.unwrap().clones;
        let again = client.request::<Remove>(removal(&removed, true)).await;
        let events = client
            .request::<Events>(EventsParams {
                handle: removed.handle,
                limit: 1,
            })
            .await;
        let handle = removed.handle;
        assert!(!removed_dir.exists());
        assert!(!paths::briefing(dir.path(), removed.id).exists());
        assert!(kept_dir.exists());
        assert!(paths::briefing(dir.path(), kept.id).exists());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, kept.id);
        assert!(
            matches!(again, Err(ClientError::Method(RemoveError::UnknownClone { handle: unknown })) if unknown == handle),
            "{again:?}"
        );
        assert!(
            matches!(events, Err(ClientError::Method(EventsError::UnknownClone { handle: unknown })) if unknown == handle),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_clone_that_has_not_ended_stays_also_when_its_removal_is_forced() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let mut refused = Vec::new();
        let mut client = connect(Arc::clone(&node));
        for state in [State::Working, State::Blocked, State::Idle, State::Error] {
            let (clone, clone_dir) = clone_in(&node, &dir, &state.to_string(), state).await;
            for force in [false, true] {
                match client.request::<Remove>(removal(&clone, force)).await {
                    Err(ClientError::Method(RemoveError::NotEnded { state, .. })) => {
                        refused.push(state);
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert!(clone_dir.exists());
        }

        assert_eq!(
            refused,
            [State::Working, State::Blocked, State::Idle, State::Error]
                .map(|state| [state; 2])
                .concat()
        );
        assert_eq!(node.store.clones(node.id).await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn a_clone_whose_checkout_cannot_be_compared_with_its_repo_stays_unless_it_is_forced() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = clone_in(&node, &dir, "s1", State::Stopped).await;
        fs::create_dir(clone_dir.join("checkout")).unwrap();
        let mut client = connect(node);

        let refused = client.request::<Remove>(removal(&clone, false)).await;
        let kept = clone_dir.exists();
        client
            .request::<Remove>(removal(&clone, true))
            .await
            .unwrap();

        assert!(
            matches!(
                &refused,
                Err(ClientError::Method(RemoveError::Unchecked { reason, .. }))
                    if reason.starts_with("cannot find the objects of /code/app: ")
            ),
            "{refused:?}"
        );
        assert!(kept);
        assert!(!clone_dir.exists());
    }

    #[tokio::test]
    async fn what_the_spool_still_holds_is_recorded_before_the_spool_goes() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = clone_in(&node, &dir, "s1", State::Stopped).await;
        let spool = clone_dir.join("spool");
        fs::create_dir(&spool).unwrap();
        spool::write(&spool, "SessionEnd", br#"{"session_id":"s1"}"#).unwrap();

        connect(Arc::clone(&node))
            .request::<Remove>(removal(&clone, true))
            .await
            .unwrap();

        let events = node.store.hook_events(clone.id, 10).await.unwrap();
        let due = node.store.due_handoff(node.id).await.unwrap().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(due.clone_id, clone.id);
        assert!(!clone_dir.exists());
    }

    #[tokio::test]
    async fn a_directory_without_write_permission_goes_and_what_a_link_leads_to_stays_as_it_is() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, clone_dir) = clone_in(&node, &dir, "s1", State::Done).await;
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o500)).unwrap();
        let module = clone_dir.join("checkout/mod/cache");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("file"), "").unwrap();
        symlink(&outside, module.join("link")).unwrap();
        for (locked, mode) in [(&module, 0o500), (&clone_dir.join("checkout/mod"), 0o000)] {
            fs::set_permissions(locked, fs::Permissions::from_mode(mode)).unwrap();
        }

        connect(node)
            .request::<Remove>(removal(&clone, true))
            .await
            .unwrap();

        let mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert!(!clone_dir.exists());
        assert_eq!(mode, 0o500);
        assert!(outside.join("file").exists());
    }

    #[tokio::test]
    async fn the_next_start_deletes_what_is_left_of_a_removed_clone_alone() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (removed, removed_dir) = clone_in(&node, &dir, "s1", State::Stopped).await;
        let (_, kept_dir) = clone_in(&node, &dir, "s2", State::Stopped).await;
        node.store.remove_clone(removed.id).await.unwrap().unwrap();
        drop(node);

        open_node(&dir).await;

        assert!(!removed_dir.exists());
        assert!(!paths::briefing(dir.path(), removed.id).exists());
        assert!(kept_dir.exists());
    }

    /// Writes what clones of `repo` were shown, as this build and an earlier one did, and gives where.
    fn show(dir: &TempDir, project: &Project, repo: &Repo) -> [PathBuf; 3] {
        let scan = paths::scan_dir(dir.path(), repo.id);
        let files = [
            paths::scan(dir.path(), repo.id),
            scan.with_extension("txt"),
            paths::decisions(dir.path(), project.id),
        ];
        for file in &files {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        files
    }

    async fn shop(node: &Node) -> (Project, Repo, Repo) {
        let add = async |name: &str| {
            let repo = new_repo(name, &format!("/code/{name}"));
            let added = node.store.add_repo(node.id, "shop", repo).await;
            added.unwrap().unwrap()
        };
        let shop = node.store.add_project(node.id, "shop", None).await;
        (shop.unwrap().unwrap(), add("api").await, add("web").await)
    }

    #[tokio::test]
    async fn a_removed_repo_takes_what_its_clones_were_shown_along_and_a_dry_run_or_a_refusal_nothing()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (shop, api, web) = shop(&node).await;
        let [kept, kept_file, decisions] = show(&dir, &shop, &api);
        let [scan, file, _] = show(&dir, &shop, &web);
        let mut client = connect(node);
        let params = |name: &str, dry_run| repo::RemoveParams {
            project: "shop".to_owned(),
            name: name.to_owned(),
            dry_run,
        };

        let told = client.request::<repo::Remove>(params("web", true)).await;
        let refused = client.request::<repo::Remove>(params("docs", false)).await;
        assert!(scan.exists() && file.exists());
        let removed = client.request::<repo::Remove>(params("web", false)).await;
        let again = client.request::<repo::Remove>(params("web", false)).await;

        let removed = removed.unwrap();
        assert_eq!(removed.repos, ["web"]);
        assert_eq!(told.unwrap(), removed);
        for (answer, unknown) in [(refused, "docs"), (again, "web")] {
            assert!(
                matches!(&answer, Err(ClientError::Method(repo::RemoveError::UnknownRepo { name, .. })) if name == unknown),
                "{answer:?}"
            );
        }
        assert!(!scan.parent().unwrap().exists() && !file.exists());
        assert!(kept.exists() && kept_file.exists() && decisions.exists());
    }

    #[tokio::test]
    async fn a_removed_project_takes_what_its_clones_were_shown_along_and_a_dry_run_nothing() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (shop, api, web) = shop(&node).await;
        let blog = node
            .store
            .add_project(node.id, "blog", Some(new_repo("blog", "/code/blog")))
            .await
            .unwrap()
            .unwrap();
        let of_blog = show(&dir, &blog, &blog.repos[0]);
        let of_shop = [show(&dir, &shop, &api), show(&dir, &shop, &web)].concat();
        let mut client = connect(node);
        let params = |dry_run| project::RemoveParams {
            name: "shop".to_owned(),
            dry_run,
        };

        let told = client.request::<project::Remove>(params(true)).await;
        assert!(of_shop.iter().all(|file| file.exists()));
        let removed = client.request::<project::Remove>(params(false)).await;
        let again = client.request::<project::Remove>(params(false)).await;

        let removed = removed.unwrap();
        assert_eq!(removed.repos, ["api", "web"]);
        assert_eq!(told.unwrap(), removed);
        assert!(
            matches!(&again, Err(ClientError::Method(project::RemoveError::UnknownProject { name })) if name == "shop"),
            "{again:?}"
        );
        assert!(!of_shop.iter().any(|file| file.exists()));
        assert!(of_blog.iter().all(|file| file.exists()));
    }

    #[tokio::test]
    async fn the_next_start_deletes_what_clones_were_shown_of_a_removed_repo_or_project_alone() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (shop, api, web) = shop(&node).await;
        let blog = node
            .store
            .add_project(node.id, "blog", Some(new_repo("blog", "/code/blog")))
            .await
            .unwrap()
            .unwrap();
        let of_blog = show(&dir, &blog, &blog.repos[0]);
        let of_web = show(&dir, &shop, &web);
        let of_api = show(&dir, &shop, &api);
        let there = |files: &[PathBuf; 3]| files.each_ref().map(|file| file.exists());

        let removed = node.store.remove_repo("shop", "web", false).await.unwrap();
        removed.unwrap();
        drop(node);
        let node = open_node(&dir).await;
        let without_web = [&of_web, &of_api, &of_blog].map(there);
        let removed = node.store.remove_project("shop", false).await.unwrap();
        removed.unwrap();
        drop(node);
        open_node(&dir).await;

        assert_eq!(without_web, [[false, false, true], [true; 3], [true; 3]]);
        assert_eq!(
            [&of_web, &of_api, &of_blog].map(there),
            [[false; 3], [false; 3], [true; 3]]
        );
    }

    #[tokio::test]
    async fn a_scan_that_cannot_be_deleted_is_named_and_left_to_the_next_start() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (_, _, web) = shop(&node).await;
        let file = paths::scan_dir(dir.path(), web.id).with_extension("txt");
        fs::create_dir_all(&file).unwrap();

        let failed = connect(node)
            .request::<repo::Remove>(repo::RemoveParams {
                project: "shop".to_owned(),
                name: "web".to_owned(),
                dry_run: false,
            })
            .await
            .unwrap_err();

        assert!(
            failed.to_string().contains(&format!(
                "repo web of project shop is removed, but the next start of the daemon has to \
                 delete the rest of its files: cannot delete {}: Is a directory (os error 21)",
                file.display()
            )),
            "{failed}"
        );
    }

    #[tokio::test]
    async fn files_that_cannot_be_deleted_are_named_and_left_to_the_next_start() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, _) = clone_in(&node, &dir, "s1", State::Stopped).await;
        let briefing = paths::briefing(dir.path(), clone.id);
        fs::remove_file(&briefing).unwrap();
        fs::create_dir(&briefing).unwrap();

        let failed = connect(node)
            .request::<Remove>(removal(&clone, false))
            .await
            .unwrap_err();

        assert!(
            failed.to_string().contains(&format!(
                "clone CT-0001 is removed, but the next start of the daemon has to delete \
                 the rest of its files: cannot delete {}: Is a directory (os error 21)",
                briefing.display()
            )),
            "{failed}"
        );
    }
}
