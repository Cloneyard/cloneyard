//! A scan as text, about 2,000 tokens even with every list at its cap.

use std::fmt::Write as _;

use cloneyard_api::repo::{Capped, Ci, CodeDir, Doc, History, Manifest, ScanResult};

/// The scan as text, headed by its remote or else by `name`, as `cy repo scan` prints it and a clone reads it.
#[must_use]
pub fn render(name: &str, scan: &ScanResult) -> String {
    let mut text = headline(name, scan);
    text.push('\n');
    if scan.head.is_none() {
        return text;
    }
    text.push('\n');
    section(&mut text, "Stack", &scan.stack, &stack(&scan.stack));
    let commands: Vec<Vec<String>> = scan
        .commands
        .items
        .iter()
        .map(|command| {
            vec![
                command_kind(command.kind),
                command.command.clone(),
                command.source.clone(),
            ]
        })
        .collect();
    section(&mut text, "Commands", &scan.commands, &commands);
    ci(&mut text, &scan.ci);
    section(&mut text, "Code", &scan.code, &code(&scan.code));
    if let Some(licence) = &scan.licence {
        let _ = match &licence.id {
            Some(id) => writeln!(text, "Licence  {id} ({})", licence.file),
            None => writeln!(text, "Licence  {}", licence.file),
        };
    }
    let _ = writeln!(text, "History  {}", history(&scan.history));
    section(&mut text, "Docs", &scan.docs, &docs(&scan.docs));
    let agent_files = if scan.agent_files.is_empty() {
        "none".to_owned()
    } else {
        scan.agent_files.join(", ")
    };
    let _ = writeln!(text, "Agent files  {agent_files}");
    text
}

/// What the scan read, named by its remote or else by `name`: `github.com/acme/app at main d207c66`, or `/code/app has no commit`.
#[must_use]
pub fn headline(name: &str, scan: &ScanResult) -> String {
    let name = scan.remote.as_deref().unwrap_or(name);
    let short = scan.head.as_deref().map(|head| &head[..head.len().min(7)]);
    match (&scan.branch, short) {
        (_, None) => format!("{name} has no commit"),
        (Some(branch), Some(head)) => format!("{name} at {branch} {head}"),
        (None, Some(head)) => format!("{name} at {head}"),
    }
}

fn stack(stack: &Capped<Manifest>) -> Vec<Vec<String>> {
    stack
        .items
        .iter()
        .map(|manifest| {
            let mut about = vec![manifest.language.clone()];
            about.extend(manifest.version.clone());
            if !manifest.members.items.is_empty() {
                about.push(format!("workspace of {}", joined(&manifest.members, ", ")));
            }
            let mut line = about.join(", ");
            if !manifest.dependencies.items.is_empty() {
                let _ = write!(line, ": {}", joined(&manifest.dependencies, ", "));
            }
            vec![manifest.path.clone(), line]
        })
        .collect()
}

fn ci(text: &mut String, ci: &Ci) {
    if ci.workflows.items.is_empty() && ci.other.is_empty() {
        return;
    }
    text.push_str("CI\n");
    let mut rows: Vec<Vec<String>> = ci
        .workflows
        .items
        .iter()
        .map(|workflow| {
            let mut line = workflow.name.clone().unwrap_or_default();
            if !workflow.events.is_empty() {
                if !line.is_empty() {
                    line.push(' ');
                }
                let _ = write!(line, "on {}", workflow.events.join(", "));
            }
            if !workflow.jobs.items.is_empty() {
                let _ = write!(line, ": {}", joined(&workflow.jobs, ", "));
            }
            vec![workflow.path.clone(), line]
        })
        .collect();
    if !ci.runs.items.is_empty() {
        rows.push(vec!["runs".to_owned(), joined(&ci.runs, "; ")]);
    }
    if !ci.other.is_empty() {
        rows.push(vec!["also".to_owned(), ci.other.join(", ")]);
    }
    indented(text, &rows);
    more(text, ci.workflows.more);
}

fn code(code: &Capped<CodeDir>) -> Vec<Vec<String>> {
    let widest = code
        .items
        .iter()
        .map(|dir| thousands(dir.lines).len())
        .max()
        .unwrap_or_default();
    code.items
        .iter()
        .map(|dir| {
            vec![
                dir.dir.clone(),
                format!(
                    "{:>widest$} {} in {}",
                    thousands(dir.lines),
                    if dir.lines == 1 { "line" } else { "lines" },
                    counted(dir.files, "file")
                ),
            ]
        })
        .collect()
}

fn history(history: &History) -> String {
    let mut line = counted(history.commits, "commit");
    if let Some(first) = history.first_commit_at {
        let _ = write!(line, " since {}", date(first));
    }
    let _ = write!(line, ", {}", counted(history.authors, "author"));
    if history.shallow {
        line.push_str(", shallow");
    }
    line
}

fn docs(docs: &Capped<Doc>) -> Vec<Vec<String>> {
    docs.items
        .iter()
        .map(|doc| {
            let mut line = doc.title.clone().unwrap_or_default();
            if !doc.headings.items.is_empty() {
                if !line.is_empty() {
                    line.push_str(": ");
                }
                line.push_str(&joined(&doc.headings, ", "));
            }
            vec![doc.path.clone(), line]
        })
        .collect()
}

/// A titled table of a capped list, with a last line for what it left out; nothing for an empty list.
fn section<T>(text: &mut String, title: &str, list: &Capped<T>, rows: &[Vec<String>]) {
    if rows.is_empty() {
        return;
    }
    text.push_str(title);
    text.push('\n');
    indented(text, rows);
    more(text, list.more);
}

fn indented(text: &mut String, rows: &[Vec<String>]) {
    for line in table(rows) {
        let _ = writeln!(text, "  {}", line.trim_end());
    }
}

fn more(text: &mut String, more: u64) {
    if more > 0 {
        let _ = writeln!(text, "  +{more} more");
    }
}

/// The items joined by `separator`, ending with `+N more` when the list left some out.
fn joined(list: &Capped<String>, separator: &str) -> String {
    let mut items = list.items.clone();
    if list.more > 0 {
        items.push(format!("+{} more", list.more));
    }
    items.join(separator)
}

fn command_kind(kind: cloneyard_api::repo::CommandKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|kind| kind.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn counted(count: u64, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {noun}{plural}", thousands(count))
}

/// A number with commas between its thousands, such as `23,612`.
fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The UTC date of a time in milliseconds since the Unix epoch, such as `2026-11-05`.
#[must_use]
pub fn date(milliseconds: i64) -> String {
    // Howard Hinnant's days-to-civil algorithm.
    let days = milliseconds.div_euclid(86_400_000) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// `text` on one line and without control characters, as text that a clone chose gets into a briefing or onto a terminal.
#[must_use]
pub fn plain(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The rows as lines of columns two spaces apart, without spaces at the end.
fn table(rows: &[Vec<String>]) -> Vec<String> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(column) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, &width)| format!("{cell:width$}"))
                .collect();
            cells.join("  ").trim_end().to_owned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cloneyard_api::repo::{
        Capped, Ci, CodeDir, CommandKind, Doc, History, Licence, Manifest, RepoCommand, ScanResult,
        Workflow,
    };

    use super::{date, plain, render, thousands};

    fn list<T>(items: Vec<T>, more: u64) -> Capped<T> {
        Capped { items, more }
    }

    fn strings(prefix: &str, count: usize, chars: usize) -> Vec<String> {
        (0..count)
            .map(|n| {
                format!(
                    "{prefix}{n:02}{}",
                    "x".repeat(chars.saturating_sub(prefix.len() + 2))
                )
            })
            .collect()
    }

    fn empty() -> ScanResult {
        ScanResult {
            at: 0,
            remote: None,
            head: None,
            branch: Some("main".to_owned()),
            history: History::default(),
            stack: Capped::default(),
            commands: Capped::default(),
            ci: Ci::default(),
            code: Capped::default(),
            licence: None,
            docs: Capped::default(),
            agent_files: Vec::new(),
        }
    }

    #[test]
    fn dates_are_utc_days_and_numbers_have_thousands_separators() {
        assert_eq!(
            [date(0), date(1_793_872_800_000), date(951_782_400_000)],
            ["1970-01-01", "2026-11-05", "2000-02-29"]
        );
        assert_eq!(
            [0, 999, 1000, 23_612, 1_234_567].map(thousands),
            ["0", "999", "1,000", "23,612", "1,234,567"]
        );
    }

    #[test]
    fn renders_each_section_with_what_its_lists_left_out() {
        let scan = ScanResult {
            remote: Some("github.com/acme/app".to_owned()),
            head: Some("d207c66aa".to_owned()),
            history: History {
                commits: 247,
                first_commit_at: Some(1_793_872_800_000),
                authors: 1,
                shallow: false,
            },
            stack: list(
                vec![Manifest {
                    path: "Cargo.toml".to_owned(),
                    language: "Rust".to_owned(),
                    version: Some("edition 2024".to_owned()),
                    members: list(vec!["crates/*".to_owned()], 0),
                    dependencies: list(vec!["anyhow".to_owned(), "serde".to_owned()], 4),
                }],
                0,
            ),
            commands: list(
                vec![
                    RepoCommand {
                        kind: CommandKind::Test,
                        command: "cargo test".to_owned(),
                        source: "Cargo.toml".to_owned(),
                        script: None,
                    },
                    RepoCommand {
                        kind: CommandKind::Install,
                        command: "npm install".to_owned(),
                        source: "web/package.json".to_owned(),
                        script: None,
                    },
                ],
                0,
            ),
            ci: Ci {
                workflows: list(
                    vec![Workflow {
                        path: ".github/workflows/ci.yml".to_owned(),
                        name: Some("CI".to_owned()),
                        events: vec!["push".to_owned(), "pull_request".to_owned()],
                        jobs: list(vec!["test".to_owned()], 0),
                    }],
                    0,
                ),
                runs: list(
                    vec!["cargo test".to_owned(), "cargo fmt --check".to_owned()],
                    9,
                ),
                other: vec!["Jenkinsfile".to_owned()],
            },
            code: list(
                vec![
                    CodeDir {
                        dir: "crates".to_owned(),
                        lines: 23_612,
                        files: 100,
                    },
                    CodeDir {
                        dir: "tools".to_owned(),
                        lines: 2307,
                        files: 1,
                    },
                ],
                0,
            ),
            licence: Some(Licence {
                id: Some("AGPL-3.0-only".to_owned()),
                file: "Cargo.toml".to_owned(),
            }),
            docs: list(
                vec![Doc {
                    path: "README.md".to_owned(),
                    title: Some("App".to_owned()),
                    headings: list(vec!["Install".to_owned()], 2),
                }],
                45,
            ),
            agent_files: vec!["CLAUDE.md".to_owned(), ".claude/".to_owned()],
            ..empty()
        };

        assert_eq!(
            render("/code/app", &scan),
            "\
github.com/acme/app at main d207c66

Stack
  Cargo.toml  Rust, edition 2024, workspace of crates/*: anyhow, serde, +4 more
Commands
  test     cargo test   Cargo.toml
  install  npm install  web/package.json
CI
  .github/workflows/ci.yml  CI on push, pull_request: test
  runs                      cargo test; cargo fmt --check; +9 more
  also                      Jenkinsfile
Code
  crates  23,612 lines in 100 files
  tools    2,307 lines in 1 file
Licence  AGPL-3.0-only (Cargo.toml)
History  247 commits since 2026-11-05, 1 author
Docs
  README.md  App: Install, +2 more
  +45 more
Agent files  CLAUDE.md, .claude/
"
        );
    }

    #[test]
    fn a_repo_without_a_commit_says_so_under_its_path() {
        assert_eq!(
            render("/code/empty", &empty()),
            "/code/empty has no commit\n"
        );
    }

    #[test]
    fn a_scan_with_every_list_over_its_cap_stays_under_8000_characters() {
        let scan = ScanResult {
            remote: Some("gitlab.example.com/acme/platform/backend-services".to_owned()),
            head: Some("d207c66".to_owned()),
            stack: list(
                (0..6)
                    .map(|n| Manifest {
                        path: format!("service-{n}/package.json"),
                        language: "JavaScript".to_owned(),
                        version: Some("node >=20.11".to_owned()),
                        members: list(strings("packages/", 3, 12), 3),
                        dependencies: list(strings("@acme/dep-", 8, 18), 40),
                    })
                    .collect(),
                4,
            ),
            commands: list(
                (0..12)
                    .map(|n| RepoCommand {
                        kind: CommandKind::Lint,
                        command: format!("pnpm run typecheck-{n:02}"),
                        source: format!("service-{n}/package.json"),
                        script: Some(format!("typecheck-{n:02}")),
                    })
                    .collect(),
                30,
            ),
            ci: Ci {
                workflows: list(
                    (0..5)
                        .map(|n| Workflow {
                            path: format!(".github/workflows/release-{n:02}.yml"),
                            name: Some(format!("Release pipeline {n}")),
                            events: vec!["push".to_owned(), "pull_request".to_owned()],
                            jobs: list(strings("job-", 6, 14), 4),
                        })
                        .collect(),
                    3,
                ),
                runs: list(strings("run ", 8, 80), 20),
                other: vec![".gitlab-ci.yml".to_owned(), "Jenkinsfile".to_owned()],
            },
            code: list(
                (0..8)
                    .map(|n| CodeDir {
                        dir: format!("service-{n}"),
                        lines: 123_456,
                        files: 1234,
                    })
                    .collect(),
                5,
            ),
            licence: Some(Licence {
                id: Some("Apache-2.0".to_owned()),
                file: "LICENSE".to_owned(),
            }),
            docs: list(
                (0..10)
                    .map(|n| Doc {
                        path: format!("docs/guides/topic-{n:02}.md"),
                        title: Some("x".repeat(40)),
                        headings: list(strings("heading ", 3, 40), 7),
                    })
                    .collect(),
                80,
            ),
            agent_files: vec![
                "CLAUDE.md".to_owned(),
                "AGENTS.md".to_owned(),
                ".claude/".to_owned(),
            ],
            ..empty()
        };

        let rendered = render("/code/backend", &scan);

        assert!(
            rendered.chars().count() < 8000,
            "{}",
            rendered.chars().count()
        );
    }

    #[test]
    fn a_plain_text_is_one_line_that_does_nothing_to_a_terminal() {
        assert_eq!(
            plain(" Run it:\n\n# Rules\r\n\u{1b}[31mcargo\u{7}\ttest \u{9b}2J"),
            "Run it: # Rules [31mcargo test 2J"
        );
    }

    #[test]
    fn the_scan_of_this_repo_stays_under_6000_characters() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let scan = crate::scan(repo).unwrap().unwrap();

        let rendered = render("cloneyard", &scan);

        assert!(rendered.chars().count() < 6000, "{rendered}");
    }
}
