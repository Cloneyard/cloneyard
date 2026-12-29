//! `cy decisions review`: what was proposed in a project, for its user to settle one by one.

use std::fmt;
use std::io::{self, BufRead, IsTerminal as _, Write};

use cloneyard_api::decision::{
    Accept, Decision, List, ListParams, Number, NumberParams, Reject, Search, SearchParams, Status,
    Supersede, SupersedeParams, Unsearched,
};
use cloneyard_rpc::ClientError;
use cloneyard_scan::text::{self, plain};

use crate::connection;
use crate::decision::only_the_user;
use crate::onboarding::read_line;

/// Asks about each proposed decision of a project, or accepts them all with `yes`, and names the clones whose sessions are still to be looked through.
pub(crate) fn review(project: Option<String>, yes: bool) -> anyhow::Result<()> {
    only_the_user()?;
    let (searched, listed) = connection::with_client(async |client| {
        let searched = client.request::<Search>(SearchParams { project }).await?;
        let params = ListParams {
            project: Some(searched.project.clone()),
            all: true,
        };
        Ok((searched, client.request::<List>(params).await?))
    })?;
    let project = searched.project;
    let mut output = io::stdout();
    if listed.proposed == 0 {
        writeln!(output, "no proposed decisions")?;
    } else if yes || io::stdin().is_terminal() {
        let settled = ask(
            &listed.decisions,
            yes,
            &mut io::stdin().lock(),
            &mut output,
            |number, verdict| settle(&project, number, verdict),
        )?;
        writeln!(output, "{settled}")?;
    } else {
        writeln!(
            output,
            "{} proposed, which only a terminal or --yes settles:",
            listed.proposed
        )?;
        for proposal in proposed(&listed.decisions) {
            write_proposal(proposal, &listed.decisions, &mut output)?;
        }
    }
    for unsearched in &searched.due {
        writeln!(output, "{}", still_due(unsearched))?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Accept,
    Reject,
    /// Accept this text in its place.
    Edit(String),
}

/// Has the daemon settle proposal `number`, or gives why it can't be.
fn settle(project: &str, number: Number, verdict: Verdict) -> anyhow::Result<Result<(), String>> {
    let project = Some(project.to_owned());
    connection::with_client(async |client| match verdict {
        Verdict::Accept => {
            let params = NumberParams { project, number };
            settled(client.request::<Accept>(params).await)
        }
        Verdict::Reject => {
            let params = NumberParams { project, number };
            settled(client.request::<Reject>(params).await)
        }
        Verdict::Edit(text) => {
            let params = SupersedeParams {
                project,
                number,
                text,
            };
            settled(client.request::<Supersede>(params).await)
        }
    })
}

fn settled<E>(answer: Result<Decision, ClientError<E>>) -> anyhow::Result<Result<(), String>>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match answer {
        Ok(_) => Ok(Ok(())),
        Err(ClientError::Method(refused)) => Ok(Err(refused.to_string())),
        Err(error) => Err(error.into()),
    }
}

/// How many proposals ended in which way.
#[derive(Debug, Default, PartialEq, Eq)]
struct Settled {
    accepted: usize,
    rejected: usize,
    skipped: usize,
}

impl fmt::Display for Settled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            accepted,
            rejected,
            skipped,
        } = self;
        write!(
            f,
            "accepted {accepted}, rejected {rejected}, skipped {skipped}"
        )
    }
}

/// Asks about each proposed one of `decisions` on `output`, unless `all` accepts them, reads the answers from `input` and has `settle` carry out each at once; the end of the input skips the rest.
fn ask(
    decisions: &[Decision],
    mut all: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
    mut settle: impl FnMut(Number, Verdict) -> anyhow::Result<Result<(), String>>,
) -> anyhow::Result<Settled> {
    let mut settled = Settled::default();
    let mut ended = false;
    for proposal in proposed(decisions) {
        if ended {
            settled.skipped += 1;
            continue;
        }
        write_proposal(proposal, decisions, output)?;
        loop {
            let answer = if all {
                Answer::All
            } else {
                answer(input, output)?
            };
            let verdict = match answer {
                Answer::Settle(verdict) => verdict,
                Answer::All => {
                    all = true;
                    Verdict::Accept
                }
                Answer::Skip => {
                    settled.skipped += 1;
                    break;
                }
                Answer::End => {
                    writeln!(output)?;
                    ended = true;
                    settled.skipped += 1;
                    break;
                }
            };
            let edited = matches!(verdict, Verdict::Edit(_));
            let rejected = verdict == Verdict::Reject;
            match settle(proposal.number, verdict)? {
                Ok(()) if rejected => settled.rejected += 1,
                Ok(()) => settled.accepted += 1,
                Err(refused) => {
                    writeln!(output, "{refused}")?;
                    // Another text can still do.
                    if edited {
                        continue;
                    }
                    settled.skipped += 1;
                }
            }
            break;
        }
    }
    Ok(settled)
}

enum Answer {
    Settle(Verdict),
    /// Accept this one and the rest.
    All,
    Skip,
    /// The input ended.
    End,
}

/// The answer about a proposal, asked again until it is one.
fn answer(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<Answer> {
    loop {
        write!(
            output,
            "Enter accepts, r rejects, e edits, s skips, a accepts this and the rest: "
        )?;
        output.flush()?;
        let Some(line) = read_line(input)? else {
            return Ok(Answer::End);
        };
        match line.as_str() {
            "" => return Ok(Answer::Settle(Verdict::Accept)),
            "r" => return Ok(Answer::Settle(Verdict::Reject)),
            "a" => return Ok(Answer::All),
            "s" => return Ok(Answer::Skip),
            "e" => {
                write!(output, "the decision: ")?;
                output.flush()?;
                let Some(text) = read_line(input)? else {
                    return Ok(Answer::End);
                };
                if !text.is_empty() {
                    return Ok(Answer::Settle(Verdict::Edit(text)));
                }
            }
            _ => writeln!(output, "answer with Enter, r, e, s or a")?,
        }
    }
}

fn proposed(decisions: &[Decision]) -> impl Iterator<Item = &Decision> {
    decisions
        .iter()
        .filter(|decision| decision.status == Status::Proposed)
}

/// Writes `proposal` with the user's words it comes from and the one of `decisions` that it would replace.
fn write_proposal(
    proposal: &Decision,
    decisions: &[Decision],
    output: &mut impl Write,
) -> io::Result<()> {
    write!(output, "{}  {}", proposal.number, text::date(proposal.at))?;
    if let Some(clone) = proposal.clone {
        write!(output, "  {clone}")?;
    }
    if let Some(repo) = &proposal.repo {
        write!(output, "  repo {repo}")?;
    }
    writeln!(output, "\n  {}", plain(&proposal.text))?;
    if let Some(said) = &proposal.said {
        writeln!(output, "  you said   {}", plain(said))?;
    }
    let replaced = decisions
        .iter()
        .find(|decision| Some(decision.number) == proposal.supersedes);
    if let Some(Decision { number, text, .. }) = replaced {
        writeln!(output, "  replaces   {number}  {}", plain(text))?;
    }
    Ok(())
}

fn still_due(unsearched: &Unsearched) -> String {
    let Unsearched { clone, reason } = unsearched;
    let failed = reason.as_ref().map_or_else(String::new, |reason| {
        format!(", after it failed: {}", plain(reason))
    });
    format!("{clone} is still to be looked through{failed}")
}

#[cfg(test)]
mod tests {
    use cloneyard_api::clone::Handle;
    use cloneyard_api::decision::{Decision, Number, Status, Unsearched};

    use super::{Settled, Verdict, ask, still_due};
    use crate::decision::tests::decision;

    /// An accepted decision and three proposals, the first of which would replace it.
    fn decisions() -> Vec<Decision> {
        let proposed = |number, text| Decision {
            clone: Some(Handle::new(7)),
            ..decision(number, Status::Proposed, text)
        };
        vec![
            decision(2, Status::Accepted, "Lists page by cursor."),
            Decision {
                said: Some("pagination by offset, like everywhere else".to_owned()),
                supersedes: Some(Number::new(2)),
                ..proposed(4, "Lists page by offset and limit, not by cursor.")
            },
            Decision {
                repo: Some("web".to_owned()),
                ..proposed(5, "Forms check on blur.")
            },
            proposed(6, "Dates are UTC."),
        ]
    }

    const ASKED: &str = "Enter accepts, r rejects, e edits, s skips, a accepts this and the rest: ";
    const FOURTH: &str = "D-4  2026-12-28  CT-0007\n\
        \x20 Lists page by offset and limit, not by cursor.\n\
        \x20 you said   pagination by offset, like everywhere else\n\
        \x20 replaces   D-2  Lists page by cursor.\n";
    const FIFTH: &str = "D-5  2026-12-28  CT-0007  repo web\n\x20 Forms check on blur.\n";
    const SIXTH: &str = "D-6  2026-12-28  CT-0007\n\x20 Dates are UTC.\n";

    struct Asked {
        settled: Settled,
        verdicts: Vec<(u32, Verdict)>,
        output: String,
    }

    /// The review with `answers`, in which `refuse` says why a verdict can't be carried out.
    fn asked(
        answers: &str,
        all: bool,
        refuse: impl Fn(u32, &Verdict) -> Option<&'static str>,
    ) -> Asked {
        let mut verdicts = Vec::new();
        let mut output = Vec::new();
        let settled = ask(
            &decisions(),
            all,
            &mut answers.as_bytes(),
            &mut output,
            |number, verdict| {
                let refused = refuse(number.get(), &verdict);
                verdicts.push((number.get(), verdict));
                Ok(refused.map_or(Ok(()), |why| Err(why.to_owned())))
            },
        )
        .unwrap();
        Asked {
            settled,
            verdicts,
            output: String::from_utf8(output).unwrap(),
        }
    }

    fn settled(accepted: usize, rejected: usize, skipped: usize) -> Settled {
        Settled {
            accepted,
            rejected,
            skipped,
        }
    }

    #[test]
    fn enter_accepts_r_rejects_and_s_skips_a_proposal_shown_with_its_quote_and_what_it_replaces() {
        let asked = asked("\nr\ns\n", false, |_, _| None);

        assert_eq!(asked.verdicts, [(4, Verdict::Accept), (5, Verdict::Reject)]);
        assert_eq!(asked.settled, settled(1, 1, 1));
        assert_eq!(
            asked.settled.to_string(),
            "accepted 1, rejected 1, skipped 1"
        );
        assert_eq!(
            asked.output,
            format!("{FOURTH}{ASKED}{FIFTH}{ASKED}{SIXTH}{ASKED}")
        );
    }

    #[test]
    fn a_accepts_the_proposal_and_the_rest_and_so_does_a_yes_without_an_answer() {
        let rest = asked("r\na\n", false, |_, _| None);
        let yes = asked("", true, |_, _| None);

        assert_eq!(
            rest.verdicts,
            [
                (4, Verdict::Reject),
                (5, Verdict::Accept),
                (6, Verdict::Accept)
            ]
        );
        assert_eq!(rest.output, format!("{FOURTH}{ASKED}{FIFTH}{ASKED}{SIXTH}"));
        assert_eq!(yes.settled, settled(3, 0, 0));
        assert_eq!(yes.output, format!("{FOURTH}{FIFTH}{SIXTH}"));
    }

    #[test]
    fn e_accepts_the_next_line_instead_and_asks_again_after_an_empty_one_or_one_that_is_refused() {
        let long = "x".repeat(501);
        let refuse = |_, verdict: &Verdict| match verdict {
            Verdict::Edit(text) if text.len() > 500 => Some("too long"),
            _ => None,
        };

        let asked = asked(
            &format!("e\n \ne\n{long}\ne\n Lists page by offset. \n"),
            false,
            refuse,
        );

        assert_eq!(
            asked.verdicts,
            [
                (4, Verdict::Edit(long)),
                (4, Verdict::Edit("Lists page by offset.".to_owned())),
            ]
        );
        assert_eq!(asked.settled, settled(1, 0, 2));
        let edit = format!("{ASKED}the decision: ");
        assert_eq!(
            asked.output,
            format!("{FOURTH}{edit}{edit}too long\n{edit}{FIFTH}{ASKED}\n")
        );
    }

    #[test]
    fn an_unknown_answer_is_asked_again_and_the_end_of_the_input_skips_the_rest() {
        let answered = asked("yes\n", false, |_, _| None);
        let in_an_edit = asked("e\n", false, |_, _| None);

        assert_eq!(answered.verdicts, []);
        assert_eq!(answered.settled, settled(0, 0, 3));
        assert_eq!(
            answered.output,
            format!("{FOURTH}{ASKED}answer with Enter, r, e, s or a\n{ASKED}\n")
        );
        assert_eq!(in_an_edit.settled, settled(0, 0, 3));
    }

    #[test]
    fn a_proposal_that_cannot_be_settled_any_more_says_why_and_the_review_goes_on() {
        let refuse = |number, _: &Verdict| (number == 4).then_some("decision D-4 is gone");

        let asked = asked("\na\n", false, refuse);

        assert_eq!(asked.settled, settled(2, 0, 1));
        assert_eq!(
            asked.output,
            format!("{FOURTH}{ASKED}decision D-4 is gone\n{FIFTH}{ASKED}{SIXTH}")
        );
    }

    #[test]
    fn a_session_that_is_not_looked_through_yet_is_named_with_why_the_last_search_failed() {
        let lines = [None, Some("Not\u{1b}[31m logged in")].map(|reason| {
            still_due(&Unsearched {
                clone: Handle::new(9),
                reason: reason.map(str::to_owned),
            })
        });

        assert_eq!(
            lines,
            [
                "CT-0009 is still to be looked through",
                "CT-0009 is still to be looked through, after it failed: Not [31m logged in",
            ]
        );
    }
}
