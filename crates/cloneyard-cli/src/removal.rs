//! Removing a project or a repo, which asks first as nothing brings back what goes with it.

use std::fmt;
use std::io::{self, BufRead, IsTerminal as _, Write};

use anyhow::bail;
use cloneyard_api::project::Removed;

use crate::output::{self, grouped, prompt};

/// What is removed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum What<'a> {
    Project(&'a str),
    Repo { project: &'a str, name: &'a str },
}

impl fmt::Display for What<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project(name) => write!(f, "project {name}"),
            Self::Repo { project, name } => write!(f, "repo {name} of project {project}"),
        }
    }
}

/// Has `remove` remove `what`, once its user has read what goes and agreed, or at once with `yes`; `remove` takes whether it only tells what would go.
pub(crate) fn remove(
    what: What<'_>,
    yes: bool,
    remove: impl Fn(bool) -> anyhow::Result<Removed>,
) -> anyhow::Result<()> {
    let mut output = output::stdout();
    if !yes {
        for line in lines(what, &remove(true)?) {
            writeln!(output, "{line}")?;
        }
        if !io::stdin().is_terminal() {
            bail!("only a terminal or --yes removes {what}");
        }
        if !agreed(&mut io::stdin().lock(), &mut output)? {
            writeln!(output, "kept {what}")?;
            return Ok(());
        }
    }
    remove(false)?;
    writeln!(output, "removed {what}")?;
    Ok(())
}

fn agreed(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<bool> {
    let answer = prompt("y removes it, anything else keeps it: ", input, output)?;
    if answer.is_none() {
        writeln!(output)?;
    }
    Ok(answer.as_deref() == Some("y"))
}

/// What goes, a line for its names and one for what belongs to it, when there is any.
fn lines(what: What<'_>, going: &Removed) -> Vec<String> {
    let Removed {
        repos,
        rules,
        properties,
        decisions,
        scans,
    } = going;
    let mut belongings = Vec::new();
    if *rules {
        belongings.push("rules".to_owned());
    }
    for (count, one, many) in [
        (*properties, "property", "properties"),
        (*decisions, "decision", "decisions"),
        (*scans, "scan", "scans"),
    ] {
        match count {
            0 => {}
            1 => belongings.push(format!("1 {one}")),
            _ => belongings.push(format!("{} {many}", grouped(count))),
        }
    }
    let with = match (what, repos.as_slice()) {
        (What::Repo { .. }, _) | (What::Project(_), []) => String::new(),
        (What::Project(_), [repo]) => format!(" with repo {repo}"),
        (What::Project(_), repos) => format!(" with repos {}", repos.join(", ")),
    };
    let mut lines = vec![format!("{what}{with}")];
    if !belongings.is_empty() {
        lines.push(format!("goes for good: {}", belongings.join(", ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use cloneyard_api::project::Removed;

    use super::{What, agreed, lines};

    const WEB: What<'_> = What::Repo {
        project: "shop",
        name: "web",
    };

    fn going(rules: bool, [properties, decisions, scans]: [u64; 3]) -> Removed {
        Removed {
            repos: vec!["web".to_owned()],
            rules,
            properties,
            decisions,
            scans,
        }
    }

    #[test]
    fn what_belongs_to_a_repo_is_counted_and_what_it_has_none_of_left_out() {
        assert_eq!(
            lines(WEB, &going(true, [4, 1200, 1])),
            [
                "repo web of project shop",
                "goes for good: rules, 4 properties, 1,200 decisions, 1 scan",
            ]
        );
        assert_eq!(
            lines(WEB, &going(false, [1, 1, 0])),
            [
                "repo web of project shop",
                "goes for good: 1 property, 1 decision",
            ]
        );
        assert_eq!(
            lines(WEB, &going(false, [0, 0, 0])),
            ["repo web of project shop"]
        );
    }

    #[test]
    fn a_project_names_the_repos_that_go_with_it() {
        let first = |repos: &[&str]| {
            let going = Removed {
                repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
                ..going(true, [0, 0, 0])
            };
            lines(What::Project("shop"), &going).swap_remove(0)
        };

        assert_eq!(first(&["api", "web"]), "project shop with repos api, web");
        assert_eq!(first(&["api"]), "project shop with repo api");
        assert_eq!(first(&[]), "project shop");
    }

    #[test]
    fn only_a_y_agrees() {
        let agreed = |answer: &str| {
            let mut output = Vec::new();
            let agreed = agreed(&mut answer.as_bytes(), &mut output).unwrap();
            (agreed, String::from_utf8(output).unwrap())
        };
        let question = "y removes it, anything else keeps it: ";

        assert_eq!(agreed("y\n"), (true, question.to_owned()));
        for answer in ["\n", "n\n", "web\n"] {
            assert_eq!(agreed(answer), (false, question.to_owned()));
        }
        assert_eq!(agreed(""), (false, format!("{question}\n")));
    }
}
