//! The working files of a `cy` command, in the data dir, as a clone writes in `/tmp`.

use std::fs::{DirBuilder, Permissions};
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
}

impl WorkDir {
    /// A new directory in `data_dir` whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// When the directory can't be created.
    pub fn create(data_dir: &Path, prefix: &str) -> anyhow::Result<Self> {
        let work = paths::work(data_dir);
        let dir = create_in(&work, prefix)
            .with_context(|| format!("cannot create a directory in {}", work.display()))?;
        Ok(Self { dir })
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

fn create_in(work: &Path, prefix: &str) -> io::Result<TempDir> {
    DirBuilder::new().recursive(true).mode(0o700).create(work)?;
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(work)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::WorkDir;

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
}
