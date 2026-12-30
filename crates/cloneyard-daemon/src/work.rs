//! The working files of a `cy` command, in the data dir, as a clone writes in `/tmp`, and the removal of those that a killed one left.

use std::fs::{self, DirBuilder, File, Permissions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::Path;

use anyhow::Context as _;
use tempfile::TempDir;

use crate::paths;

/// A directory for the working files of one `cy` command, which goes with everything in it when it is dropped.
#[derive(Debug)]
pub struct WorkDir {
    dir: TempDir,
    /// A shared lock on the directory of all commands, which keeps a daemon that starts from clearing it.
    _in_use: File,
}

impl WorkDir {
    /// A new directory in `data_dir` whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// When the directory can't be created.
    pub fn create(data_dir: &Path, prefix: &str) -> anyhow::Result<Self> {
        let work = paths::work(data_dir);
        let (dir, in_use) = create_in(&work, prefix)
            .with_context(|| format!("cannot create a directory in {}", work.display()))?;
        Ok(Self {
            dir,
            _in_use: in_use,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Removes the directory, which a drop does without telling of a failure.
    ///
    /// # Errors
    ///
    /// When the directory can't be removed.
    pub fn close(self) -> anyhow::Result<()> {
        let path = self.path().to_owned();
        self.dir
            .close()
            .with_context(|| format!("cannot remove {}", path.display()))
    }
}

fn create_in(work: &Path, prefix: &str) -> io::Result<(TempDir, File)> {
    DirBuilder::new().recursive(true).mode(0o700).create(work)?;
    let in_use = File::open(work)?;
    in_use.lock_shared()?;
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(work)?;
    Ok((dir, in_use))
}

/// Removes what killed commands left in `data_dir`, or nothing while a command runs that has a [`WorkDir`] there.
pub(crate) fn clear(data_dir: &Path) -> anyhow::Result<()> {
    let work = paths::work(data_dir);
    match clear_in(&work) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("cannot clear {}", work.display()))
        }
        _ => Ok(()),
    }
}

fn clear_in(work: &Path) -> io::Result<()> {
    let lock = File::open(work)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    for left in fs::read_dir(work)? {
        fs::remove_dir_all(left?.path())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{WorkDir, clear};

    #[test]
    fn names_the_directory_where_it_cannot_create_one() {
        let data = TempDir::new().unwrap();
        let work = data.path().join("work");
        fs::write(&work, "").unwrap();

        let error = WorkDir::create(data.path(), "scan-").unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("cannot create a directory in {}", work.display())
        );
    }

    #[test]
    fn names_the_directory_it_cannot_remove() {
        let data = TempDir::new().unwrap();
        let dir = WorkDir::create(data.path(), "scan-").unwrap();
        let path = dir.path().to_owned();
        fs::remove_dir(&path).unwrap();

        let error = dir.close().unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("cannot remove {}", path.display())
        );
    }

    #[test]
    fn clearing_removes_what_is_left_once_no_command_has_a_directory_there() {
        let data = TempDir::new().unwrap();
        let left = data.path().join("work/scan-left");
        fs::create_dir_all(left.join("repo")).unwrap();
        let running = WorkDir::create(data.path(), "rules-").unwrap();

        clear(data.path()).unwrap();
        let kept = (left.exists(), running.path().exists());
        running.close().unwrap();
        clear(data.path()).unwrap();

        assert_eq!(kept, (true, true));
        assert_eq!(fs::read_dir(data.path().join("work")).unwrap().count(), 0);
    }

    #[test]
    fn clearing_a_data_dir_where_no_command_ran_does_nothing() {
        let data = TempDir::new().unwrap();

        clear(data.path()).unwrap();

        assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);
    }

    #[test]
    fn names_the_directory_it_cannot_clear() {
        let data = TempDir::new().unwrap();
        let work = data.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("notes"), "").unwrap();

        let error = clear(data.path()).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("cannot clear {}", work.display())
        );
    }
}
