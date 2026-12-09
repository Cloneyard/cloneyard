use std::collections::BTreeMap;

/// A blob over this size is never read.
const LARGEST: u64 = 1024 * 1024;
/// A NUL in this many first bytes makes a blob binary, as git decides it.
const SNIFF: usize = 8000;

/// One entry of a commit's tree.
pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) id: String,
    pub(crate) size: Option<u64>,
    /// A file, not a symlink or a submodule.
    pub(crate) regular: bool,
}

/// What gives the content of a blob by its id.
pub(crate) trait Read {
    fn read(&mut self, id: &str) -> anyhow::Result<Vec<u8>>;
}

/// The files of a commit, read only when asked for.
pub(crate) struct Files<'a> {
    entries: BTreeMap<String, Entry>,
    reader: Box<dyn Read + 'a>,
}

impl<'a> Files<'a> {
    pub(crate) fn new(entries: Vec<Entry>, reader: impl Read + 'a) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|entry| (entry.path.clone(), entry))
                .collect(),
            reader: Box::new(reader),
        }
    }

    /// The paths of the regular files, sorted.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.entries
            .values()
            .filter(|entry| entry.regular)
            .map(|entry| entry.path.clone())
            .collect()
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

    /// The text of the regular file at `path`, or `None` when there is none or it is too large or binary.
    pub(crate) fn text(&mut self, path: &str) -> anyhow::Result<Option<String>> {
        let Some(entry) = self.entries.get(path).filter(|entry| entry.regular) else {
            return Ok(None);
        };
        if entry.size.is_none_or(|size| size > LARGEST) {
            return Ok(None);
        }
        let content = self.reader.read(&entry.id)?;
        if content[..content.len().min(SNIFF)].contains(&0) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&content).into_owned()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::{Entry, Files, Read};

    /// Blobs whose ids are their paths.
    struct Texts(BTreeMap<String, Vec<u8>>);

    impl Read for Texts {
        fn read(&mut self, id: &str) -> anyhow::Result<Vec<u8>> {
            Ok(self.0[id].clone())
        }
    }

    /// The regular files `files`, each a path and its content.
    pub(crate) fn files(files: &[(&str, &str)]) -> Files<'static> {
        bytes(
            &files
                .iter()
                .map(|(path, text)| (*path, text.as_bytes()))
                .collect::<Vec<_>>(),
        )
    }

    pub(crate) fn bytes(files: &[(&str, &[u8])]) -> Files<'static> {
        let entries = files
            .iter()
            .map(|(path, content)| Entry {
                path: (*path).to_owned(),
                id: (*path).to_owned(),
                size: Some(content.len() as u64),
                regular: true,
            })
            .collect();
        let texts = files
            .iter()
            .map(|(path, content)| ((*path).to_owned(), content.to_vec()))
            .collect();
        Files::new(entries, Texts(texts))
    }

    #[test]
    fn a_blob_with_a_nul_near_its_start_is_binary() {
        let mut files = bytes(&[("logo.png", b"\x89PNG\0\x01"), ("notes.txt", b"plain\n")]);

        assert_eq!(files.text("logo.png").unwrap(), None);
        assert_eq!(files.text("notes.txt").unwrap().as_deref(), Some("plain\n"));
    }

    #[test]
    fn a_directory_is_there_when_a_path_is_under_it() {
        let files = files(&[(".claude/settings.json", "{}"), (".claudeignore", "")]);

        assert!(files.has_dir(".claude"));
        assert!(!files.has_dir(".clau"));
        assert!(!files.has_dir(".claudeignore"));
    }
}
