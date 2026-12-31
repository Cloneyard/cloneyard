//! What clones don't get of the daemon's environment.

use std::env;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;

use tokio::process::Command;

/// What the names of variables that hold a secret end with, in upper or lower case.
const SECRETS: &[&[u8]] = &[
    b"TOKEN",
    b"SECRET",
    b"PASSWORD",
    b"API_KEY",
    b"ACCESS_KEY",
    b"SECRET_KEY",
    b"PRIVATE_KEY",
];

/// Keeps the daemon's variables that are named like a secret from `command`, but the `allowed` ones.
pub(crate) fn withhold_secrets(command: &mut Command, allowed: &[String]) {
    for (name, _) in env::vars_os() {
        if is_secret(&name) && !allowed.iter().any(|allowed| name == allowed.as_str()) {
            command.env_remove(name);
        }
    }
}

fn is_secret(name: &OsStr) -> bool {
    let name = name.as_bytes().to_ascii_uppercase();
    SECRETS.iter().any(|secret| name.ends_with(secret))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::is_secret;

    #[test]
    fn a_variable_is_a_secret_by_the_end_of_its_name_in_any_case() {
        for name in [
            "GITHUB_TOKEN",
            "CLIENT_SECRET",
            "PGPASSWORD",
            "OPENAI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "STRIPE_SECRET_KEY",
            "SSH_PRIVATE_KEY",
            "npm_config_//registry.npmjs.org/:_authToken",
        ] {
            assert!(is_secret(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "TOKENIZERS_PARALLELISM", "GPG_KEY", "SSH_AUTH_SOCK"] {
            assert!(!is_secret(OsStr::new(name)), "{name}");
        }
    }
}
