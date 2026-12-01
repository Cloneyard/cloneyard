//! Claude Code's own settings of an account, in `.claude.json` in its config directory.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, bail};
use serde_json::{Map, Value};

/// Held while this process changes a `.claude.json`, so two changes don't race for the same temporary file.
static CHANGING: Mutex<()> = Mutex::new(());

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
    let mut config: Map<String, Value> = match fs::read(&path) {
        Ok(json) => {
            serde_json::from_slice(&json).with_context(|| format!("invalid {}", path.display()))?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    edit(&mut config, &path)?;
    let json = serde_json::to_vec_pretty(&config)?;
    // A new file, as a clone can write the account's directory and put a link in its place.
    let temporary = dir.join(".claude.json.cloneyard");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| file.write_all(&json))
        .with_context(|| format!("cannot write {}", temporary.display()))?;
    fs::rename(&temporary, &path).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{skip_onboarding, trust};

    fn config(dir: &TempDir) -> Value {
        serde_json::from_slice(&fs::read(dir.path().join(".claude.json")).unwrap()).unwrap()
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
        assert!(!dir.path().join(".claude.json.cloneyard").exists());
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
    fn a_change_refuses_to_write_through_a_file_in_place_of_its_temporary_one() {
        let dir = TempDir::new().unwrap();
        let temporary = dir.path().join(".claude.json.cloneyard");
        fs::write(&temporary, "planted").unwrap();

        let error = trust(dir.path(), "/c").unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot write {}: File exists (os error 17)",
                temporary.display()
            )
        );
        assert_eq!(fs::read_to_string(&temporary).unwrap(), "planted");
    }
}
