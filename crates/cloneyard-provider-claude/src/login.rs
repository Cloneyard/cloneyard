//! The login of an account, in its config directory: which Claude account it is of, and how a new one gets there.

use std::fmt;
use std::path::Path;

use anyhow::{Context as _, bail};
use serde::Deserialize;

use crate::config;

/// The file in a config directory that holds the tokens of its login.
const CREDENTIALS: &str = ".credentials.json";

/// The Claude account of a login and the organization it is used in, as `oauthAccount` in `.claude.json` names them.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    account_uuid: String,
    organization_uuid: String,
    email_address: String,
    organization_name: Option<String>,
}

impl Identity {
    /// Whether `other` is the same account in the same organization, whatever they are called now.
    #[must_use]
    pub fn is(&self, other: &Self) -> bool {
        self.account_uuid == other.account_uuid && self.organization_uuid == other.organization_uuid
    }
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.email_address)?;
        match &self.organization_name {
            Some(name) => write!(f, " ({name})"),
            None => Ok(()),
        }
    }
}

/// Whose login the config directory `dir` has, or had before it ran out, and `None` when it names nobody.
///
/// # Errors
///
/// When `.claude.json` in `dir` can't be read, or its `oauthAccount` isn't an account.
pub fn identity(dir: &Path) -> anyhow::Result<Option<Identity>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Config {
        oauth_account: Option<Identity>,
    }

    let path = dir.join(".claude.json");
    let Some(json) =
        config::read(&path).with_context(|| format!("cannot read {}", path.display()))?
    else {
        return Ok(None);
    };
    let config: Config =
        serde_json::from_slice(&json).with_context(|| format!("invalid {}", path.display()))?;
    Ok(config.oauth_account)
}

/// Gives the config directory `to` the login of `from`, and nothing else from there; a `claude` that runs on `to` takes it at its next turn.
///
/// # Errors
///
/// When `from` has no login, or the login can't be written to `to`, which then keeps its own.
pub fn give(from: &Path, to: &Path) -> anyhow::Result<()> {
    let path = from.join(CREDENTIALS);
    let Some(login) =
        config::read(&path).with_context(|| format!("cannot read {}", path.display()))?
    else {
        bail!("cannot read {}: it is missing", path.display());
    };
    config::replace(to, CREDENTIALS, &login)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::Path;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{give, identity};

    fn account(account: &str, organization: &str, email: &str) -> Value {
        json!({
            "accountUuid": account,
            "organizationUuid": organization,
            "emailAddress": email,
            "organizationName": "Acme",
        })
    }

    /// A config directory whose `.claude.json` holds `config`.
    fn dir_with(config: &Value) -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".claude.json"), config.to_string()).unwrap();
        dir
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
    fn an_identity_is_the_account_in_its_organization_whatever_its_email() {
        let [known, renamed, other_account, other_organization] = [
            account("a1", "o1", "me@example.com"),
            account("a1", "o1", "new@example.com"),
            account("a2", "o1", "me@example.com"),
            account("a1", "o2", "me@example.com"),
        ]
        .map(|account| {
            let dir = dir_with(&json!({"numStartups": 1, "oauthAccount": account}));
            identity(dir.path()).unwrap().unwrap()
        });

        assert_eq!(known.to_string(), "me@example.com (Acme)");
        assert_eq!(
            [renamed, other_account, other_organization].map(|other| known.is(&other)),
            [true, false, false]
        );
    }

    #[test]
    fn a_directory_without_an_oauth_account_has_no_identity() {
        let logged_out = dir_with(&json!({"hasCompletedOnboarding": true}));
        let empty = TempDir::new().unwrap();

        for dir in [logged_out, empty] {
            assert!(identity(dir.path()).unwrap().is_none());
        }
    }

    #[test]
    fn an_identity_names_the_file_that_holds_no_account() {
        let dir = dir_with(&json!({"oauthAccount": {"emailAddress": "me@example.com"}}));

        let error = identity(dir.path()).unwrap_err();

        let path = dir.path().join(".claude.json");
        let error = format!("{error:#}");
        let expected = format!("invalid {}: missing field `accountUuid`", path.display());
        assert!(error.starts_with(&expected), "{error}");
    }

    #[test]
    fn give_puts_only_the_login_in_place_of_the_old_one() {
        let [from, to] = ["new", "old"].map(|login| {
            let dir = dir_with(&json!({"from": login}));
            fs::write(dir.path().join(".credentials.json"), login).unwrap();
            dir
        });
        fs::write(from.path().join("history.jsonl"), "").unwrap();

        give(from.path(), to.path()).unwrap();

        let login = to.path().join(".credentials.json");
        assert_eq!(fs::read_to_string(&login).unwrap(), "new");
        let mode = fs::metadata(&login).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        assert_eq!(names(to.path()), [".claude.json", ".credentials.json"]);
        let config = fs::read_to_string(to.path().join(".claude.json")).unwrap();
        assert_eq!(config, r#"{"from":"old"}"#);
    }

    #[test]
    fn give_replaces_a_link_that_a_clone_left_and_not_the_file_it_leads_to() {
        let [from, to, outside] = [(); 3].map(|()| TempDir::new().unwrap());
        fs::write(from.path().join(".credentials.json"), "new").unwrap();
        let target = outside.path().join("notes");
        fs::write(&target, "mine").unwrap();
        let login = to.path().join(".credentials.json");
        symlink(&target, &login).unwrap();

        give(from.path(), to.path()).unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
        assert!(fs::symlink_metadata(&login).unwrap().is_file());
        assert_eq!(fs::read_to_string(&login).unwrap(), "new");
    }

    #[test]
    fn give_names_the_login_that_is_missing_and_keeps_the_old_one() {
        let [from, to] = [(); 2].map(|()| TempDir::new().unwrap());
        fs::write(to.path().join(".credentials.json"), "old").unwrap();

        let error = give(from.path(), to.path()).unwrap_err();

        let missing = from.path().join(".credentials.json");
        assert_eq!(
            format!("{error:#}"),
            format!("cannot read {}: it is missing", missing.display())
        );
        let kept = fs::read_to_string(to.path().join(".credentials.json")).unwrap();
        assert_eq!(kept, "old");
    }
}
