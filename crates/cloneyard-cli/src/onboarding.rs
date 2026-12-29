use std::io::{self, BufRead, IsTerminal as _, Write};

use cloneyard_api::project::Repo;
use cloneyard_api::property::{Key, Proposal, Propose, ProposeParams, Set, SetParams, Value};
use cloneyard_api::repo::{Scan, ScanParams};
use cloneyard_scan::text::headline;

use crate::output::table;
use crate::{connection, property, repo};

/// Scans `repo` of `project`, then asks about each property the scan proposes and sets the values taken: with `yes` every proposed one, and without a terminal on stdin none, printing the commands that would set them. A repo that can't be scanned stays added, with a warning.
pub(crate) fn scan_and_propose(project: &str, repo: &Repo, yes: bool) -> anyhow::Result<()> {
    let params = ScanParams {
        path: repo.path.clone(),
    };
    let scanned = connection::with_client_within(repo::SCAN_TIMEOUT, async |client| {
        Ok(client.request::<Scan>(params).await?)
    });
    let scan = match scanned {
        Ok(scan) => scan,
        Err(error) => {
            eprintln!(
                "cannot scan {}: {error:#}; cy repo scan {} tries again",
                repo.name, repo.path
            );
            return Ok(());
        }
    };
    let headline = headline(&repo.path, &scan);
    if scan.head.is_some() {
        println!("scanned {headline}");
    } else {
        println!("{headline}");
    }
    let params = ProposeParams {
        project: project.to_owned(),
        repo: repo.name.clone(),
    };
    let proposals = connection::with_client(async |client| {
        Ok(client.request::<Propose>(params).await?.proposals)
    })?;
    if proposals.is_empty() {
        return Ok(());
    }
    let taken = if yes {
        proposals
            .into_iter()
            .map(|proposal| (proposal.key, proposal.value))
            .collect()
    } else if io::stdin().is_terminal() {
        println!();
        ask(&proposals, &mut io::stdin().lock(), &mut io::stdout())?
    } else {
        println!("the scan proposes these properties, which only a terminal or --yes sets:");
        for proposal in &proposals {
            println!("{}", command(project, &repo.name, proposal));
        }
        return Ok(());
    };
    set(project, &repo.name, taken)
}

/// Sets each of `taken` on repo `repo` of `project` and prints what it is now.
fn set(project: &str, repo: &str, taken: Vec<(Key, String)>) -> anyhow::Result<()> {
    let lines = connection::with_client(async |client| {
        let mut lines = Vec::new();
        for (key, value) in taken {
            let params = SetParams {
                project: Some(project.to_owned()),
                repo: Some(repo.to_owned()),
                key: key.to_string(),
                value: Value::Text(value),
            };
            let properties = client.request::<Set>(params).await?;
            lines.push(property::line(property::of(&properties, key.as_str())?));
        }
        Ok(lines)
    })?;
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Asks about each proposal on `output` and gives the values taken, reading the answers from `input`: Enter takes the value, a number one of the candidates, `e` a value typed on the next line and `s` nothing; the end of the input skips the rest.
fn ask(
    proposals: &[Proposal],
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Vec<(Key, String)>> {
    let mut taken = Vec::new();
    for proposal in proposals {
        writeln!(output, "{} = {}", proposal.key, proposal.value)?;
        let listed = if proposal.candidates.len() > 1 {
            let rows: Vec<Vec<String>> = proposal
                .candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| {
                    vec![
                        (index + 1).to_string(),
                        candidate.value.clone(),
                        candidate.source.clone(),
                    ]
                })
                .collect();
            for line in table(&rows, 0..0) {
                writeln!(output, "  {}", line.trim_end())?;
            }
            proposal.candidates.len()
        } else {
            0
        };
        let question = if listed > 0 {
            "Enter takes it, a number takes another, e edits, s skips: "
        } else {
            "Enter takes it, e edits, s skips: "
        };
        match answer(proposal, listed, question, input, output)? {
            Answer::Take(value) => taken.push((proposal.key, value)),
            Answer::Skip => {}
            Answer::End => return Ok(taken),
        }
    }
    Ok(taken)
}

enum Answer {
    Take(String),
    Skip,
    /// The input ended.
    End,
}

/// The answer about `proposal`, asked again until it is one.
fn answer(
    proposal: &Proposal,
    listed: usize,
    question: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Answer> {
    loop {
        write!(output, "{question}")?;
        output.flush()?;
        let Some(line) = read_line(input)? else {
            return Ok(Answer::End);
        };
        match line.as_str() {
            "" => return Ok(Answer::Take(proposal.value.clone())),
            "s" => return Ok(Answer::Skip),
            "e" => {
                write!(output, "{} = ", proposal.key)?;
                output.flush()?;
                let Some(value) = read_line(input)? else {
                    return Ok(Answer::End);
                };
                if !value.is_empty() {
                    return Ok(Answer::Take(value));
                }
            }
            number => {
                if let Ok(index) = number.parse::<usize>()
                    && (1..=listed).contains(&index)
                {
                    return Ok(Answer::Take(proposal.candidates[index - 1].value.clone()));
                }
                if listed > 0 {
                    writeln!(
                        output,
                        "answer with Enter, a number from 1 to {listed}, e or s"
                    )?;
                } else {
                    writeln!(output, "answer with Enter, e or s")?;
                }
            }
        }
    }
}

/// The next line of `input` without the whitespace around it, or `None` at its end.
pub(crate) fn read_line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

/// The `cy prop set` command that sets `proposal` on repo `repo` of `project`.
fn command(project: &str, repo: &str, proposal: &Proposal) -> String {
    format!(
        "cy prop set {} {} --project {} --repo {}",
        proposal.key,
        quoted(&proposal.value),
        quoted(project),
        quoted(repo)
    )
}

/// `text` as a shell word: as it is when it needs no quotes, and in single quotes otherwise.
fn quoted(text: &str) -> String {
    let plain = !text.is_empty()
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@' | '=')
        });
    if plain {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use cloneyard_api::property::{Candidate, Key, Proposal};

    use super::{ask, command, quoted};

    fn proposal(key: Key, value: &str, candidates: &[(&str, &str)]) -> Proposal {
        Proposal {
            key,
            value: value.to_owned(),
            candidates: candidates
                .iter()
                .map(|(value, source)| Candidate {
                    value: (*value).to_owned(),
                    source: (*source).to_owned(),
                })
                .collect(),
        }
    }

    fn proposals() -> Vec<Proposal> {
        vec![
            proposal(
                Key::Install,
                "composer install && npm install",
                &[
                    ("composer install", "composer.json"),
                    ("npm install", "package.json"),
                ],
            ),
            proposal(
                Key::Test,
                "composer run test",
                &[("composer run test", "composer.json")],
            ),
            proposal(Key::Branch, "main", &[("main", "origin/HEAD")]),
        ]
    }

    fn asked(answers: &str) -> (Vec<(Key, String)>, String) {
        let mut output = Vec::new();
        let taken = ask(&proposals(), &mut answers.as_bytes(), &mut output).unwrap();
        (taken, String::from_utf8(output).unwrap())
    }

    #[test]
    fn enter_takes_the_value_and_s_skips_it() {
        let (taken, output) = asked("\n\ns\n");

        assert_eq!(
            taken,
            [
                (Key::Install, "composer install && npm install".to_owned()),
                (Key::Test, "composer run test".to_owned()),
            ]
        );
        assert_eq!(
            output,
            "install = composer install && npm install\n\
             \x20 1  composer install  composer.json\n\
             \x20 2  npm install       package.json\n\
             Enter takes it, a number takes another, e edits, s skips: \
             test = composer run test\n\
             Enter takes it, e edits, s skips: \
             branch = main\n\
             Enter takes it, e edits, s skips: "
        );
    }

    #[test]
    fn a_number_takes_a_candidate_and_e_the_value_typed_next() {
        let (taken, _) = asked("2\ne\n  composer test  \n\n");

        assert_eq!(
            taken,
            [
                (Key::Install, "npm install".to_owned()),
                (Key::Test, "composer test".to_owned()),
                (Key::Branch, "main".to_owned()),
            ]
        );
    }

    #[test]
    fn another_answer_asks_again() {
        let (taken, output) = asked("3\nyes\ns\n7\ns\n\n");

        assert_eq!(taken, [(Key::Branch, "main".to_owned())]);
        assert_eq!(
            output
                .matches("answer with Enter, a number from 1 to 2, e or s\n")
                .count(),
            2
        );
        assert!(output.contains("answer with Enter, e or s\n"), "{output:?}");
    }

    #[test]
    fn the_end_of_the_input_skips_the_rest() {
        let (taken, _) = asked("\n");

        assert_eq!(
            taken,
            [(Key::Install, "composer install && npm install".to_owned())]
        );
        assert_eq!(asked("e\n").0, []);
    }

    #[test]
    fn a_proposal_prints_as_the_command_that_sets_it() {
        let [install, _, branch] = <[Proposal; 3]>::try_from(proposals()).unwrap();

        assert_eq!(
            command("crm", "crm backend", &install),
            "cy prop set install 'composer install && npm install' --project crm --repo 'crm backend'"
        );
        assert_eq!(
            command("crm", "web", &branch),
            "cy prop set branch main --project crm --repo web"
        );
        assert_eq!(quoted("it's"), r"'it'\''s'");
        assert_eq!(quoted(""), "''");
    }
}
