use std::collections::BTreeMap;

use cloneyard_api::repo::{Capped, CodeDir};

use crate::capped;
use crate::files::Files;

const DIRS: usize = 10;

/// The extensions of source files; docs, data and lock files don't count.
const SOURCE: &[&str] = &[
    "astro", "bash", "c", "cc", "cjs", "clj", "cljs", "cpp", "cs", "css", "cts", "cxx", "dart",
    "elm", "erl", "ex", "exs", "fish", "fs", "go", "groovy", "h", "hcl", "hh", "hpp", "hrl", "hs",
    "html", "hxx", "java", "jl", "js", "jsx", "kt", "kts", "less", "lua", "m", "mjs", "ml", "mli",
    "mm", "mts", "nim", "php", "pl", "pm", "proto", "ps1", "py", "pyi", "r", "rb", "rs", "sass",
    "scala", "scss", "sh", "sol", "sql", "svelte", "swift", "tf", "ts", "tsx", "twig", "vb", "vue",
    "zig", "zsh",
];

/// The non-blank lines and the number of source files per top-level directory, most lines first.
pub(crate) fn code(files: &mut Files<'_>) -> anyhow::Result<Capped<CodeDir>> {
    let mut dirs: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for path in files.paths() {
        let name = path.rsplit('/').next().unwrap_or(&path);
        let Some((_, extension)) = name.rsplit_once('.') else {
            continue;
        };
        if !SOURCE.contains(&extension.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(text) = files.text(&path)? else {
            continue;
        };
        let dir = path.split_once('/').map_or(".", |(dir, _)| dir);
        let counted = dirs.entry(dir.to_owned()).or_default();
        counted.0 += lines(&text);
        counted.1 += 1;
    }
    let mut dirs: Vec<CodeDir> = dirs
        .into_iter()
        .map(|(dir, (lines, files))| CodeDir { dir, lines, files })
        .collect();
    dirs.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.dir.cmp(&b.dir)));
    Ok(capped(dirs, DIRS))
}

fn lines(text: &str) -> u64 {
    text.lines().filter(|line| !line.trim().is_empty()).count() as u64
}

#[cfg(test)]
mod tests {
    use cloneyard_api::repo::CodeDir;

    use super::{code, lines};
    use crate::files::tests::{bytes, files};

    fn dir(dir: &str, lines: u64, files: u64) -> CodeDir {
        CodeDir {
            dir: dir.to_owned(),
            lines,
            files,
        }
    }

    #[test]
    fn counts_lines_that_are_not_blank_with_crlf_and_without_a_final_newline() {
        assert_eq!(
            [
                lines("fn main() {\n\n    run();\n}\n"),
                lines("a\r\n\r\n  \t\r\nb"),
                lines(""),
            ],
            [3, 2, 0]
        );
    }

    #[test]
    fn counts_source_files_per_top_level_directory_most_lines_first() {
        let mut files = files(&[
            ("src/main.rs", "fn main() {}\n"),
            ("src/lib/mod.RS", "a\nb\nc\n"),
            ("build.rs", "fn main() {}\n"),
            ("tests/it.rs", "a\nb\n"),
            ("docs/guide.md", "# Guide\n"),
            ("package-lock.json", "{}\n"),
            ("Cargo.lock", "x\n"),
            ("tools/run", "#!/bin/sh\n"),
        ]);

        assert_eq!(
            code(&mut files).unwrap().items,
            [dir("src", 4, 2), dir("tests", 2, 1), dir(".", 1, 1)]
        );
    }

    #[test]
    fn a_binary_file_does_not_count() {
        let mut files = bytes(&[("src/data.rs", b"\0\x01\x02"), ("src/lib.rs", b"a\n")]);

        assert_eq!(code(&mut files).unwrap().items, [dir("src", 1, 1)]);
    }
}
