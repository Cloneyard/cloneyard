use std::collections::BTreeMap;

/// One entry of a commit's tree.
pub(crate) struct Entry {
    pub(crate) path: String,
}

/// The files of a commit.
pub(crate) struct Files {
    entries: BTreeMap<String, Entry>,
}

impl Files {
    pub(crate) fn new(entries: Vec<Entry>) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|entry| (entry.path.clone(), entry))
                .collect(),
        }
    }

    /// Whether the commit has `path`, as a file, a symlink or a submodule.
    pub(crate) fn has(&self, path: &str) -> bool {
        self.entries.contains_key(path)
    }

    /// Whether the commit has anything under directory `dir`.
    pub(crate) fn has_dir(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.entries
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(path, _)| path.starts_with(&prefix))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Entry, Files};

    /// The regular files at `paths`.
    pub(crate) fn files(paths: &[&str]) -> Files {
        Files::new(
            paths
                .iter()
                .map(|path| Entry {
                    path: (*path).to_owned(),
                })
                .collect(),
        )
    }

    #[test]
    fn a_directory_is_there_when_a_path_is_under_it() {
        let files = files(&[".claude/settings.json", ".claudeignore"]);

        assert!(files.has_dir(".claude"));
        assert!(!files.has_dir(".clau"));
        assert!(!files.has_dir(".claudeignore"));
    }
}
