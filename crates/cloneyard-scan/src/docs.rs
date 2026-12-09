use std::path::Path;

use cloneyard_api::repo::{Capped, Doc};

use crate::files::Files;
use crate::{capped, cut};

const DOCS: usize = 10;
const HEADINGS: usize = 3;
const HEADING_CHARS: usize = 40;

/// The Markdown files outside dot-directories: those at the top level, then those in `docs/`, then the rest, each by path.
pub(crate) fn docs(files: &mut Files<'_>) -> anyhow::Result<Capped<Doc>> {
    let mut paths: Vec<String> = files
        .paths()
        .into_iter()
        .filter(|path| {
            Path::new(path).extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("mdx")
            }) && !path.split('/').any(|part| part.starts_with('.'))
        })
        .collect();
    paths.sort_by_key(|path| {
        let place = if !path.contains('/') {
            0
        } else if path.starts_with("docs/") {
            1
        } else {
            2
        };
        (place, path.clone())
    });
    let mut docs = Vec::new();
    for path in paths {
        let text = files.text(&path)?.unwrap_or_default();
        docs.push(doc(&path, &text));
    }
    Ok(capped(docs, DOCS))
}

/// The doc at `path` from its text.
pub(crate) fn doc(path: &str, text: &str) -> Doc {
    let mut lines = text.lines().peekable();
    let mut title = None;
    if lines.peek().is_some_and(|line| line.trim_end() == "---") {
        lines.next();
        for line in lines.by_ref() {
            if line.trim_end() == "---" {
                break;
            }
            if let Some(value) = line.strip_prefix("title:") {
                title = Some(cut(value.trim().trim_matches(['"', '\'']), HEADING_CHARS));
            }
        }
    }
    let changelog = path
        .rsplit('/')
        .next()
        .is_some_and(|name| name.to_ascii_uppercase().starts_with("CHANGELOG"));
    let mut headings = Vec::new();
    let mut fence: Option<&str> = None;
    for line in lines {
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = ["```", "~~~"]
            .into_iter()
            .find(|open| trimmed.starts_with(open))
        {
            fence = Some(open);
            continue;
        }
        if let Some(heading) = line.strip_prefix("# ") {
            title.get_or_insert_with(|| cut(&text_of(heading), HEADING_CHARS));
        } else if let Some(heading) = line.strip_prefix("## ")
            && !changelog
        {
            headings.push(cut(&text_of(heading), HEADING_CHARS));
        }
    }
    Doc {
        path: path.to_owned(),
        title,
        headings: capped(headings, HEADINGS),
    }
}

/// A heading without its closing `#`s.
fn text_of(heading: &str) -> String {
    heading.trim().trim_end_matches('#').trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{doc, docs};
    use crate::files::tests::files;

    #[test]
    fn a_doc_gives_its_title_and_the_headings_outside_code_blocks() {
        let text = "\
# Guide #

Text.

```bash
## not a heading
```

## Install
~~~
# nor this
~~~
### Deeper
## Use it ##
";

        let doc = doc("docs/guide.md", text);

        assert_eq!(doc.title.as_deref(), Some("Guide"));
        assert_eq!(doc.headings.items, ["Install", "Use it"]);
    }

    #[test]
    fn front_matter_gives_the_title() {
        let doc = doc(
            "docs/index.mdx",
            "---\ntitle: \"Getting started\"\n---\n\n## First steps\n",
        );

        assert_eq!(doc.title.as_deref(), Some("Getting started"));
        assert_eq!(doc.headings.items, ["First steps"]);
    }

    #[test]
    fn a_changelog_gives_its_title_only() {
        let doc = doc("CHANGELOG.md", "# Changelog\n\n## 0.2.0\n\n## 0.1.0\n");

        assert_eq!(
            (doc.title.as_deref(), doc.headings.items.len()),
            (Some("Changelog"), 0)
        );
    }

    #[test]
    fn caps_the_headings_and_cuts_each_to_40_characters() {
        let text = format!(
            "## {}\n## b\n## c\n## d\n## e\n## f\n## g\n",
            "a".repeat(60)
        );

        let headings = doc("README.md", &text).headings;

        assert_eq!((headings.items.len(), headings.more), (3, 4));
        assert_eq!(headings.items[0].chars().count(), 40);
    }

    #[test]
    fn lists_the_top_level_docs_then_docs_then_the_rest_outside_dot_directories() {
        let mut files = files(&[
            ("crates/api/README.md", ""),
            ("docs/projects.mdx", ""),
            ("README.md", ""),
            (".github/PULL_REQUEST_TEMPLATE.md", ""),
            ("CONTRIBUTING.md", ""),
            ("docs/adr/0001-agpl.md", ""),
            ("src/main.rs", ""),
        ]);

        let paths: Vec<String> = docs(&mut files)
            .unwrap()
            .items
            .into_iter()
            .map(|doc| doc.path)
            .collect();

        assert_eq!(
            paths,
            [
                "CONTRIBUTING.md",
                "README.md",
                "docs/adr/0001-agpl.md",
                "docs/projects.mdx",
                "crates/api/README.md"
            ]
        );
    }
}
