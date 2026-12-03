//! Landlock: what a clone reads and writes.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::{fs, io};

use landlock::{
    ABI, Access as _, AccessFs, BitFlags, CompatLevel, Compatible as _, PathBeneath, Ruleset,
    RulesetAttr as _, RulesetCreatedAttr as _, RulesetStatus, Scope,
};
use rustix::fs::{Mode, OFlags};

use crate::{Error, Policy};

/// The newest ABI whose rights the rules use; ABI v9 adds `ResolveUnix`, which would also stop datagram sockets outside the writable paths.
const NEWEST: ABI = ABI::V6;

/// Whether the kernel has Landlock, enabled.
pub(crate) fn supported() -> bool {
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .and_then(Ruleset::create)
        .is_ok()
}

/// Restricts this process and the ones it starts to `policy`; the first ABI is required, and what later ones add applies where the kernel has it.
pub(crate) fn restrict(policy: &Policy) -> Result<(), Error> {
    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))?
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(NEWEST))?
        .scope(Scope::from_all(NEWEST))?
        .create()?;
    for rule in rules(policy) {
        if let Some(rule) = open(rule)? {
            ruleset = ruleset.add_rule(rule)?;
        }
    }
    if ruleset.restrict_self()?.ruleset == RulesetStatus::NotEnforced {
        return Err(Error::NoLandlock);
    }
    Ok(())
}

/// `rule` on its path, looked up once, as a second lookup can find it gone; nothing when a path that isn't required can't be opened.
fn open(rule: Rule) -> Result<Option<PathBeneath<File>>, Error> {
    let opened = rustix::fs::open(&rule.path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .map_err(io::Error::from)
        .and_then(|fd| {
            let file = File::from(fd);
            Ok((file.metadata()?.is_dir(), file))
        });
    let (is_dir, file) = match opened {
        Ok(opened) => opened,
        Err(_) if !rule.required => return Ok(None),
        Err(error) => {
            return Err(Error::Open {
                path: rule.path,
                error,
            });
        }
    };
    let access = if is_dir {
        rule.access
    } else {
        rule.access & AccessFs::from_file(NEWEST)
    };
    Ok(Some(PathBeneath::new(file, access)))
}

struct Rule {
    path: PathBuf,
    access: BitFlags<AccessFs>,
    /// Whether a missing path is an error, rather than a path that went away since it was listed.
    required: bool,
}

fn rules(policy: &Policy) -> Vec<Rule> {
    let read = AccessFs::from_read(NEWEST);
    let rule = |path: &Path, access, required| Rule {
        path: path.to_owned(),
        access,
        required,
    };
    let mut rules = Vec::new();
    if policy.hidden.is_empty() {
        rules.push(rule(Path::new("/"), read, true));
    } else {
        // Listing reveals only names, and without it on `/` a clone couldn't list the parents of its own directory.
        rules.push(rule(Path::new("/"), AccessFs::ReadDir.into(), true));
        let mut trees = Vec::new();
        around(Path::new("/"), &policy.hidden, &mut trees);
        rules.extend(trees.iter().map(|tree| rule(tree, read, false)));
    }
    rules.extend(policy.visible.iter().map(|path| rule(path, read, true)));
    rules.extend(
        policy
            .writable
            .iter()
            .map(|path| rule(path, AccessFs::from_all(NEWEST), true)),
    );
    rules
}

/// Adds to `trees` every entry of `dir` that neither is nor holds a hidden path, and goes down into those that hold one.
fn around(dir: &Path, hidden: &[PathBuf], trees: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(real) = fs::canonicalize(&path) else {
            continue;
        };
        if hidden.iter().any(|hidden| real.starts_with(hidden)) {
            continue;
        }
        if hidden.iter().any(|hidden| hidden.starts_with(&real)) {
            // A symlink to a parent of a hidden path stays closed; its target is walked where it is.
            if real == path {
                around(&path, hidden, trees);
            }
            continue;
        }
        trees.push(real);
    }
}

#[cfg(test)]
mod tests {
    use landlock::AccessFs;
    use tempfile::TempDir;

    use super::{NEWEST, Rule, open};

    #[test]
    fn a_listed_path_that_is_gone_gets_no_rule() {
        let dir = TempDir::new().unwrap();
        let rule = Rule {
            path: dir.path().join("gone"),
            access: AccessFs::from_read(NEWEST),
            required: false,
        };

        let opened = open(rule).unwrap();

        assert!(opened.is_none());
    }
}
