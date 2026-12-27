//! The records of the clone processes a daemon runs, a file each in the runtime dir, by which the next daemon ends the ones that a killed daemon left behind.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use rustix::process::{Pid, Signal};
use tokio::time::Instant;
use ulid::Ulid;

use crate::process;

/// How long a process has to go after SIGKILL before the daemon stops waiting for it.
const KILL_WAIT: Duration = Duration::from_secs(2);

/// Where a daemon with `runtime_dir` records the processes of its clones.
pub(crate) fn dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("processes")
}

/// Records in `dir` that `pid` is the process of clone `clone`, with its start time, which tells it from a later process with the same pid.
pub(crate) fn record(dir: &Path, clone: Ulid, pid: u32) -> anyhow::Result<()> {
    let Some((_, started)) = stat(pid) else {
        return Ok(());
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join(clone.to_string());
    fs::write(&path, format!("{pid} {started}\n"))
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Removes the record of clone `clone` from `dir`, once its process has ended.
pub(crate) fn forget(dir: &Path, clone: Ulid) {
    let path = dir.join(clone.to_string());
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(file = %path.display(), %error, "cannot remove a process record");
        }
    }
}

/// Ends the processes that the records in `dir` name and that still run, but those of the clones in `kept`, with SIGTERM to the group of each and SIGKILL after `grace`, removes their records and gives the clones it ended.
pub(crate) async fn end(dir: &Path, grace: Duration, kept: &[Ulid]) -> Vec<Ulid> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "cannot list the process records");
            return Vec::new();
        }
    };
    let mut left = Vec::new();
    let mut clones = Vec::new();
    for entry in entries.flatten() {
        let clone = entry
            .file_name()
            .to_str()
            .and_then(|name| Ulid::from_string(name).ok());
        if clone.is_some_and(|clone| kept.contains(&clone)) {
            continue;
        }
        let path = entry.path();
        let recorded = fs::read_to_string(&path).ok().and_then(|text| parse(&text));
        if let Some((pid, started)) = recorded
            && stat(pid).is_some_and(|(_, now)| now == started)
            && let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw)
        {
            process::signal(group, Signal::TERM);
            left.push((pid, started, group));
            clones.extend(clone);
        }
        if let Err(error) = fs::remove_file(&path) {
            tracing::warn!(file = %path.display(), %error, "cannot remove a process record");
        }
    }
    gone(&left, Instant::now() + grace).await;
    for (pid, started, group) in &left {
        if alive(*pid, *started) {
            process::signal(*group, Signal::KILL);
        }
    }
    gone(&left, Instant::now() + KILL_WAIT).await;
    clones
}

/// Waits until none of `processes` runs any more, or until `deadline`.
async fn gone(processes: &[(u32, u64, Pid)], deadline: Instant) {
    while Instant::now() < deadline
        && processes
            .iter()
            .any(|(pid, started, _)| alive(*pid, *started))
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The pid and the start time in a record.
fn parse(record: &str) -> Option<(u32, u64)> {
    let (pid, started) = record.trim_end().split_once(' ')?;
    Some((pid.parse().ok()?, started.parse().ok()?))
}

/// Whether the process with `pid` that started at `started` still runs.
fn alive(pid: u32, started: u64) -> bool {
    stat(pid).is_some_and(|(state, now)| now == started && state != 'Z')
}

/// The state and the start time, in clock ticks since boot, of process `pid`, from `/proc/<pid>/stat`.
fn stat(pid: u32) -> Option<(char, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before the last `)` can hold spaces and parentheses.
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let started = fields.nth(18)?.parse().ok()?;
    Some((state, started))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use rustix::process::{Pid, Signal};
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use ulid::Ulid;

    use super::{end, forget, record, stat};
    use crate::process;

    fn sh(dir: &TempDir, script: &str) -> Child {
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("DIR", dir.path())
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    /// Ends `child` with the processes its shell started, which a kill of the shell alone leaves running.
    async fn stop(mut child: Child) {
        if let Some(group) = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(Pid::from_raw)
        {
            process::signal(group, Signal::KILL);
        }
        child.wait().await.unwrap();
    }

    async fn wait_for(path: &Path) {
        for _ in 0..1000 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {}", path.display());
    }

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_record_holds_the_pid_and_the_start_time_of_the_process_until_it_is_forgotten() {
        let dir = TempDir::new().unwrap();
        let records = dir.path().join("run/processes");
        let clone = Ulid::generate();
        let child = sh(&dir, "sleep 1000");
        let pid = child.id().unwrap();

        record(&records, clone, pid).unwrap();

        let (_, started) = stat(pid).unwrap();
        let written = fs::read_to_string(records.join(clone.to_string())).unwrap();
        forget(&records, clone);
        forget(&records, clone);
        assert_eq!(written, format!("{pid} {started}\n"));
        assert_eq!(names(&records), Vec::<String>::new());
        stop(child).await;
    }

    #[tokio::test]
    async fn a_recorded_process_that_still_runs_is_ended_with_its_children_and_its_record_removed()
    {
        let dir = TempDir::new().unwrap();
        let records = dir.path().join("processes");
        let mut child = sh(
            &dir,
            "sleep 1000 & echo $! > \"$DIR/pid\"; mv \"$DIR/pid\" \"$DIR/child\"; wait",
        );
        wait_for(&dir.path().join("child")).await;
        let grandchild = fs::read_to_string(dir.path().join("child")).unwrap();
        let clone = Ulid::generate();
        record(&records, clone, child.id().unwrap()).unwrap();

        let ended = end(&records, Duration::from_secs(5), &[]).await;

        let status = child.wait().await.unwrap();
        assert_eq!(ended, [clone]);
        assert!(!status.success(), "{status:?}");
        assert_eq!(names(&records), Vec::<String>::new());
        for _ in 0..1000 {
            if !Path::new("/proc").join(grandchild.trim()).exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("process {grandchild} is still there");
    }

    #[tokio::test]
    async fn a_recorded_process_that_ignores_sigterm_gets_sigkill_after_the_grace() {
        let dir = TempDir::new().unwrap();
        let records = dir.path().join("processes");
        let mut child = sh(&dir, "trap '' TERM; touch \"$DIR/ready\"; sleep 1000");
        wait_for(&dir.path().join("ready")).await;
        let clone = Ulid::generate();
        record(&records, clone, child.id().unwrap()).unwrap();

        let ended = end(&records, Duration::from_millis(100), &[]).await;

        let status = child.wait().await.unwrap();
        assert_eq!(ended, [clone]);
        assert_eq!(status.to_string(), "signal: 9 (SIGKILL)");
    }

    #[tokio::test]
    async fn a_record_of_another_process_with_the_pid_or_of_none_is_removed_and_nothing_is_ended() {
        let dir = TempDir::new().unwrap();
        let records = dir.path().join("processes");
        fs::create_dir(&records).unwrap();
        let mut child = sh(&dir, "sleep 1000");
        let pid = child.id().unwrap();
        let (_, started) = stat(pid).unwrap();
        fs::write(records.join("reused"), format!("{pid} {}\n", started + 1)).unwrap();
        fs::write(records.join("broken"), "not a record").unwrap();
        fs::write(records.join("gone"), "4194304 1\n").unwrap();

        let ended = end(&records, Duration::from_millis(100), &[]).await;

        assert_eq!(ended, []);
        assert_eq!(names(&records), Vec::<String>::new());
        assert_eq!(child.try_wait().unwrap(), None);
        stop(child).await;
    }

    #[tokio::test]
    async fn ending_the_processes_of_a_missing_directory_ends_nothing() {
        let dir = TempDir::new().unwrap();

        let ended = end(
            &dir.path().join("processes"),
            Duration::from_millis(100),
            &[],
        )
        .await;

        assert_eq!(ended, []);
    }

    #[tokio::test]
    async fn the_process_and_the_record_of_a_kept_clone_stay() {
        let dir = TempDir::new().unwrap();
        let records = dir.path().join("processes");
        let mut child = sh(&dir, "sleep 1000");
        let clone = Ulid::generate();
        record(&records, clone, child.id().unwrap()).unwrap();

        let ended = end(&records, Duration::from_millis(100), &[clone]).await;

        assert_eq!(ended, []);
        assert_eq!(names(&records), [clone.to_string()]);
        assert_eq!(child.try_wait().unwrap(), None);
        stop(child).await;
    }
}
