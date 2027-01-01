use std::env;
use std::path::{Path, PathBuf};

use anyhow::bail;
use cloneyard_api::decision::{
    Accept, Add, AddParams, Decision, List, ListParams, ListResult, Number, NumberParams, Reject,
    Status, Supersede, SupersedeParams,
};
use cloneyard_daemon::decision::{Proposal, propose};
use cloneyard_daemon::spool;
use cloneyard_scan::text;

use crate::connection;
use crate::output::{self, table};

/// The spool of the clone that `cy` runs in, when it runs in one.
fn spool() -> Option<PathBuf> {
    env::var_os(spool::VARIABLE).map(PathBuf::from)
}

/// Proposes a decision about the project of the clone that `cy` runs in.
fn propose_in_clone(
    spool: &Path,
    project: Option<&str>,
    proposal: &Proposal,
) -> anyhow::Result<()> {
    if project.is_some() {
        bail!("a clone proposes decisions only for its own project, so leave out --project");
    }
    propose(spool, proposal)?;
    output::line("proposed the decision; it holds once your user accepts it")?;
    Ok(())
}

/// Refuses in a clone, as its user settles what it proposed; an unsandboxed one reaches the daemon.
pub(crate) fn only_the_user() -> anyhow::Result<()> {
    if spool().is_some() {
        bail!("a clone can't accept or reject a decision, only its user can");
    }
    Ok(())
}

/// Adds a decision that holds at once and prints its number, or in a clone proposes it.
pub(crate) fn add(
    project: Option<String>,
    repo: Option<String>,
    text: String,
) -> anyhow::Result<()> {
    if let Some(spool) = spool() {
        let proposal = Proposal {
            text,
            repo,
            supersedes: None,
        };
        return propose_in_clone(&spool, project.as_deref(), &proposal);
    }
    let params = AddParams {
        project,
        repo,
        text,
    };
    let added = connection::with_client(async |client| Ok(client.request::<Add>(params).await?))?;
    output::line(added.number)?;
    Ok(())
}

/// Adds a decision that holds at once in place of another and prints its number, or in a clone proposes it.
pub(crate) fn supersede(
    project: Option<String>,
    number: Number,
    text: String,
) -> anyhow::Result<()> {
    if let Some(spool) = spool() {
        let proposal = Proposal {
            text,
            repo: None,
            supersedes: Some(number.to_string()),
        };
        return propose_in_clone(&spool, project.as_deref(), &proposal);
    }
    let params = SupersedeParams {
        project,
        number,
        text,
    };
    let added =
        connection::with_client(async |client| Ok(client.request::<Supersede>(params).await?))?;
    output::line(added.number)?;
    Ok(())
}

pub(crate) fn accept(project: Option<String>, number: Number) -> anyhow::Result<()> {
    only_the_user()?;
    let params = NumberParams { project, number };
    let accepted =
        connection::with_client(async |client| Ok(client.request::<Accept>(params).await?))?;
    output::line(format_args!("accepted {}", accepted.number))?;
    Ok(())
}

pub(crate) fn reject(project: Option<String>, number: Number) -> anyhow::Result<()> {
    only_the_user()?;
    let params = NumberParams { project, number };
    let rejected =
        connection::with_client(async |client| Ok(client.request::<Reject>(params).await?))?;
    output::line(format_args!("rejected {}", rejected.number))?;
    Ok(())
}

/// Prints the decisions of a project that hold, or with `all` every one with its status, and how many are proposed when they aren't among them.
pub(crate) fn list(project: Option<String>, all: bool) -> anyhow::Result<()> {
    let params = ListParams { project, all };
    let listed =
        connection::with_client(async |client| Ok(client.request::<List>(params).await?))?;
    for line in lines(&listed, all) {
        output::line(line)?;
    }
    Ok(())
}

fn lines(listed: &ListResult, all: bool) -> Vec<String> {
    let mut rows: Vec<Vec<String>> = listed
        .decisions
        .iter()
        .map(|decision| cells(decision, all))
        .collect();
    let empty: Vec<bool> = (0..rows.first().map_or(0, Vec::len))
        .map(|column| rows.iter().all(|row| row[column].is_empty()))
        .collect();
    for row in &mut rows {
        let mut empty = empty.iter();
        row.retain(|_| empty.next() != Some(&true));
    }
    let mut lines = table(&rows, 0..0);
    if listed.proposed > 0 && !all {
        lines.push(format!(
            "{} proposed: cy decisions review --project {}",
            listed.proposed, listed.project
        ));
    }
    if lines.is_empty() {
        lines.push("no decisions".to_owned());
    }
    lines
}

/// The number, the day, who decided, with `all` the status and the decision on the other side of a replacement, the repo and the text.
fn cells(decision: &Decision, all: bool) -> Vec<String> {
    let mut cells = vec![
        decision.number.to_string(),
        text::date(decision.at),
        decision
            .clone
            .map_or_else(|| "you".to_owned(), |clone| clone.to_string()),
    ];
    if all {
        cells.push(decision.status.to_string());
        cells.push(match (decision.superseded_by, decision.supersedes) {
            (Some(by), _) => format!("replaced by {by}"),
            (None, Some(replaces)) if decision.status != Status::Rejected => {
                format!("replaces {replaces}")
            }
            _ => String::new(),
        });
    }
    cells.push(
        decision
            .repo
            .as_ref()
            .map_or_else(String::new, |repo| format!("repo {repo}")),
    );
    cells.push(decision.text.clone());
    cells
}

#[cfg(test)]
pub(crate) mod tests {
    use cloneyard_api::clone::Handle;
    use cloneyard_api::decision::{Decision, ListResult, Number, Status};
    use ulid::Ulid;

    use super::lines;

    pub(crate) fn decision(number: u32, status: Status, text: &str) -> Decision {
        Decision {
            id: Ulid::nil(),
            number: Number::new(number),
            project: "app".to_owned(),
            repo: None,
            text: text.to_owned(),
            said: None,
            status,
            clone: None,
            session: None,
            at: 1_798_416_000_000,
            supersedes: None,
            superseded_by: None,
        }
    }

    fn listed(decisions: Vec<Decision>, proposed: u64) -> ListResult {
        ListResult {
            project: "app".to_owned(),
            decisions,
            proposed,
        }
    }

    #[test]
    fn lines_name_who_decided_and_the_repo_and_then_how_many_are_proposed() {
        let dates = decision(1, Status::Accepted, "Dates in the API are UTC.");
        let forms = Decision {
            repo: Some("web".to_owned()),
            clone: Some(Handle::new(7)),
            ..decision(
                4,
                Status::Accepted,
                "Forms check a field when it loses focus.",
            )
        };

        assert_eq!(
            lines(&listed(vec![dates.clone(), forms], 1), false),
            [
                "D-1  2026-12-28  you                Dates in the API are UTC.",
                "D-4  2026-12-28  CT-0007  repo web  Forms check a field when it loses focus.",
                "1 proposed: cy decisions review --project app",
            ]
        );
        assert_eq!(
            lines(&listed(vec![dates], 0), false),
            ["D-1  2026-12-28  you  Dates in the API are UTC."]
        );
        assert_eq!(lines(&listed(Vec::new(), 0), false), ["no decisions"]);
    }

    #[test]
    fn lines_of_all_name_the_status_and_the_other_decision_of_a_replacement() {
        let cursor = Decision {
            superseded_by: Some(Number::new(3)),
            ..decision(1, Status::Superseded, "Lists page by cursor.")
        };
        let rejected = Decision {
            supersedes: Some(Number::new(1)),
            ..decision(2, Status::Rejected, "Lists don't page.")
        };
        let offset = Decision {
            supersedes: Some(Number::new(1)),
            ..decision(3, Status::Accepted, "Lists page by offset.")
        };
        let proposed = Decision {
            clone: Some(Handle::new(7)),
            ..decision(4, Status::Proposed, "Dates in the API are UTC.")
        };

        assert_eq!(
            lines(&listed(vec![cursor, rejected, offset, proposed], 1), true),
            [
                "D-1  2026-12-28  you      superseded  replaced by D-3  Lists page by cursor.",
                "D-2  2026-12-28  you      rejected                     Lists don't page.",
                "D-3  2026-12-28  you      accepted    replaces D-1     Lists page by offset.",
                "D-4  2026-12-28  CT-0007  proposed                     Dates in the API are UTC.",
            ]
        );
    }
}
