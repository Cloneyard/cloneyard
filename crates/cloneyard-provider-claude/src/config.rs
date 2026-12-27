//! Claude Code's own settings of an account, in `.claude.json` in its config directory.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, bail};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use serde_json::{Map, Value};

/// Held while this process changes a `.claude.json`, so no change is lost to another one that read the file before it.
static CHANGING: Mutex<()> = Mutex::new(());

/// The most bytes a `.claude.json` may have.
const LIMIT: u64 = 16 * 1024 * 1024;

/// Marks Claude Code's first-run screens, the theme picker and the welcome screen, as seen in `dir`.
///
/// # Errors
///
/// When `.claude.json` in `dir` can't be read or written, or holds no JSON object.
pub fn skip_onboarding(dir: &Path) -> anyhow::Result<()> {
    change(dir, |config, _| {
        config.insert("hasCompletedOnboarding".to_owned(), Value::Bool(true));
        Ok(())
    })
}

/// Marks `folder` as trusted in `dir`, so `claude` starts there without asking whether to trust it.
///
/// # Errors
///
/// When `.claude.json` in `dir` can't be read or written, or its `projects` aren't JSON objects.
pub fn trust(dir: &Path, folder: &str) -> anyhow::Result<()> {
    change(dir, |config, path| {
        let projects = config
            .entry("projects")
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(projects) = projects.as_object_mut() else {
            bail!("invalid {}: projects is not an object", path.display());
        };
        let project = projects
            .entry(folder)
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(project) = project.as_object_mut() else {
            bail!(
                "invalid {}: the project {folder} is not an object",
                path.display()
            );
        };
        project.insert("hasTrustDialogAccepted".to_owned(), Value::Bool(true));
        Ok(())
    })
}

/// Reads `.claude.json` in `dir`, or an empty object when it is missing, lets `edit` change it and puts it back in one rename.
fn change(
    dir: &Path,
    edit: impl FnOnce(&mut Map<String, Value>, &Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let path = dir.join(".claude.json");
    let kept = read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut config: Map<String, Value> = match kept {
        Some(json) => {
            serde_json::from_slice(&json).with_context(|| format!("invalid {}", path.display()))?
        }
        None => Map::new(),
    };
    edit(&mut config, &path)?;
    let json = serde_json::to_vec_pretty(&config)?;
    // Under a random name, as a clone can write the account's directory and leave anything at a name it knows.
    tempfile::Builder::new()
        .prefix(".claude.json.cloneyard-")
        .tempfile_in(dir)
        .and_then(|mut temporary| {
            temporary.write_all(&json)?;
            temporary.persist(&path)?;
            Ok(())
        })
        .with_context(|| format!("cannot write {}", path.display()))
}

/// What the regular file at `path` holds, or `None` when it is missing; a clone can put anything there and change it at any time, so the checks are on the descriptor that is read, opened without following a link or waiting for a FIFO's writer.
fn read(path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(opened) => File::from(opened),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => bail!("it is a symbolic link"),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        bail!("it is not a regular file");
    }
    let mut file = file.take(LIMIT + 1);
    let mut json = Vec::new();
    file.read_to_end(&mut json)?;
    if file.limit() == 0 {
        bail!("it has more than {LIMIT} bytes");
    }
    Ok(Some(json))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use rustix::fs::{CWD, Mode, mkfifoat};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{LIMIT, read, skip_onboarding, trust};

    fn config(dir: &TempDir) -> Value {
        serde_json::from_slice(&fs::read(dir.path().join(".claude.json")).unwrap()).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn trust_marks_the_folder_and_keeps_every_other_key() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join(".claude.json"),
            json!({
                "numStartups": 3,
                "projects": {
                    "/data/clones/a/checkout": {"allowedTools": ["Bash"]},
                    "/code/app": {"hasTrustDialogAccepted": false},
                },
            })
            .to_string(),
        )
        .unwrap();

        trust(dir.path(), "/data/clones/a/checkout").unwrap();
        trust(dir.path(), "/data/clones/b/checkout").unwrap();

        assert_eq!(
            config(&dir),
            json!({
                "numStartups": 3,
                "projects": {
                    "/data/clones/a/checkout": {"allowedTools": ["Bash"], "hasTrustDialogAccepted": true},
                    "/data/clones/b/checkout": {"hasTrustDialogAccepted": true},
                    "/code/app": {"hasTrustDialogAccepted": false},
                },
            })
        );
        assert_eq!(names(dir.path()), [".claude.json"]);
    }

    #[test]
    fn skip_onboarding_writes_a_file_that_is_missing() {
        let dir = TempDir::new().unwrap();

        skip_onboarding(dir.path()).unwrap();

        assert_eq!(config(&dir), json!({"hasCompletedOnboarding": true}));
    }

    #[test]
    fn a_change_names_the_file_that_is_no_json_object_or_has_odd_projects() {
        let mut errors = Vec::new();
        for kept in ["[1]", r#"{"projects": []}"#, r#"{"projects": {"/c": 1}}"#] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join(".claude.json");
            fs::write(&path, kept).unwrap();

            let error = trust(dir.path(), "/c").unwrap_err();

            errors.push(format!("{error:#}").replace(&path.display().to_string(), "<path>"));
            assert_eq!(fs::read_to_string(&path).unwrap(), kept);
        }

        assert_eq!(
            errors,
            [
                "invalid <path>: invalid type: sequence, expected a map at line 1 column 0",
                "invalid <path>: projects is not an object",
                "invalid <path>: the project /c is not an object",
            ]
        );
    }

    #[test]
    fn a_change_refuses_a_link_a_fifo_a_directory_and_a_file_over_the_limit() {
        let elsewhere = TempDir::new().unwrap();
        let hidden = elsewhere.path().join("hidden.json");
        fs::write(&hidden, r#"{"token": "hidden"}"#).unwrap();
        let plants: [&dyn Fn(&Path); 4] = [
            &|path| symlink(&hidden, path).unwrap(),
            &|path| mkfifoat(CWD, path, Mode::RWXU).unwrap(),
            &|path| fs::create_dir(path).unwrap(),
            &|path| File::create(path).unwrap().set_len(LIMIT + 1).unwrap(),
        ];

        let errors = plants.map(|plant| {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join(".claude.json");
            plant(&path);

            let error = trust(dir.path(), "/c").unwrap_err();

            assert_eq!(names(dir.path()), [".claude.json"]);
            format!("{error:#}").replace(&path.display().to_string(), "<path>")
        });

        assert_eq!(
            errors,
            [
                "cannot read <path>: it is a symbolic link",
                "cannot read <path>: it is not a regular file",
                "cannot read <path>: it is not a regular file",
                "cannot read <path>: it has more than 16777216 bytes",
            ]
        );
    }

    #[test]
    fn read_takes_a_file_up_to_the_limit() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".claude.json");
        File::create(&path).unwrap().set_len(LIMIT).unwrap();

        let json = read(&path).unwrap().unwrap();

        assert_eq!(u64::try_from(json.len()).unwrap(), LIMIT);
    }

    #[test]
    fn a_change_passes_by_what_was_left_as_a_temporary_file() {
        let dir = TempDir::new().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, "mine").unwrap();
        symlink(&elsewhere, dir.path().join(".claude.json.cloneyard")).unwrap();
        fs::write(dir.path().join(".claude.json.cloneyard-a1b2c3"), "{").unwrap();

        skip_onboarding(dir.path()).unwrap();
        trust(dir.path(), "/c").unwrap();

        assert_eq!(
            config(&dir),
            json!({
                "hasCompletedOnboarding": true,
                "projects": {"/c": {"hasTrustDialogAccepted": true}},
            })
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "mine");
        assert_eq!(
            names(dir.path()),
            [
                ".claude.json",
                ".claude.json.cloneyard",
                ".claude.json.cloneyard-a1b2c3",
                "elsewhere",
            ]
        );
    }

    #[test]
    fn a_change_names_the_file_it_cannot_write() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");

        let error = format!("{:#}", trust(&missing, "/c").unwrap_err());

        let expected = format!(
            "cannot write {}: No such file or directory (os error 2)",
            missing.join(".claude.json").display()
        );
        assert!(error.starts_with(&expected), "{error}");
    }
}
