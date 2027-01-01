#![warn(clippy::print_stdout)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use cloneyard_api::clone::Handle;
use cloneyard_api::decision::Number;
use cloneyard_holder::Size;

use crate::usage::Period;

mod account;
mod attach;
mod claude;
mod clone;
mod connection;
mod decision;
mod holder;
mod hook;
mod onboarding;
mod output;
mod ping;
mod project;
mod property;
mod removal;
mod repo;
mod review;
mod rpc;
mod rules;
mod url;
mod usage;

// A fixed name, so `cy --version` also prints "cloneyard <version>".
#[derive(Debug, Parser)]
#[command(name = "cloneyard", version, about, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Add an account
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// List the accounts with their providers and directories
    Accounts,
    /// Show an interactive clone in this terminal and type into it, starting it again when it has no process; Ctrl+] detaches
    Attach {
        /// The clone's handle, such as CT-0042 or ct-42
        handle: Handle,
    },
    /// Run, message, show, stop or remove a clone
    Clone {
        #[command(subcommand)]
        command: CloneCommand,
    },
    /// List the clones with their projects, repos, accounts, modes and states
    Clones,
    /// Run the daemon in the foreground
    Daemon,
    /// Add a decision to a project, or accept, reject or replace one
    Decision {
        #[command(subcommand)]
        command: DecisionCommand,
    },
    /// List the decisions of a project that hold, with who made them and when
    #[command(args_conflicts_with_subcommands = true)]
    Decisions {
        #[command(subcommand)]
        command: Option<DecisionsCommand>,
        /// The project, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// Add the proposed, rejected and superseded ones, each with its status
        #[arg(long)]
        all: bool,
    },
    /// Hold a program on a PTY of its own and serve it on a socket, as the daemon does for every interactive clone
    #[command(hide = true)]
    Holder {
        /// The socket to serve the program on
        #[arg(long)]
        socket: PathBuf,
        /// The clone's spool, which gets each state the program reports
        #[arg(long)]
        spool: PathBuf,
        /// The file that gets the program's exit code once it has ended, before the socket goes
        #[arg(long)]
        exit: Option<PathBuf>,
        /// The width of the PTY
        #[arg(long)]
        cols: u16,
        /// The height of the PTY
        #[arg(long)]
        rows: u16,
        /// The program and its arguments
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Write the JSON on stdin into the clone's spool, as Claude Code does for each hook of a clone
    #[command(hide = true)]
    Hook {
        /// The hook, such as `PreToolUse`
        event: String,
    },
    /// Check that the daemon answers, and how fast
    Ping,
    /// Add a project, with or without a repo
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// List the projects with the names, paths and remotes of their repos
    Projects,
    /// Set, unset or show the properties clones use: yours, a project's and a repo's
    Prop {
        #[command(subcommand)]
        command: PropCommand,
    },
    /// Add a repo to a project, or scan one
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Look at the daemon's API
    Rpc {
        #[command(subcommand)]
        command: RpcCommand,
    },
    /// Edit or show the rules clones start with: yours, a project's and a repo's
    Rules {
        #[command(subcommand)]
        command: RulesCommand,
    },
    /// Enter a clone's sandbox and run a program in it, as the daemon does for every clone
    #[command(hide = true)]
    Sandbox {
        /// What the clone may read and write, in JSON
        policy: String,
        /// The program and its arguments
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Show the tokens and the cost of each project: its clones and the turns that Cloneyard runs over what they did
    #[command(args_conflicts_with_subcommands = true)]
    Usage {
        #[command(subcommand)]
        command: Option<UsageCommand>,
        /// How far back to count, such as 30m, 12h or 7d
        #[arg(long, default_value = "7d")]
        since: Period,
        /// Count only this project
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum AccountCommand {
    /// Log in to Claude Code in a directory of its own and add it as an account
    Add {
        /// The name of the account, which also names its directory
        name: String,
    },
    /// Log in to the same Claude account again, once its login has run out; its clones and their sessions stay
    Login {
        /// The name of the account
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum CloneCommand {
    /// Delete the files of clones that have ended and take them off the list; their usage, handoffs and decisions stay
    Rm {
        /// The clones' handles, such as CT-0042 or ct-42
        #[arg(required = true, value_name = "HANDLE")]
        handles: Vec<Handle>,
        /// Remove them also with commits and files that are nowhere else, which are then lost
        #[arg(long)]
        force: bool,
    },
    /// Start a clone on an account, in a checkout of a project's repo, and print its handle
    Run {
        /// The project whose repo the clone gets a checkout of
        #[arg(long)]
        project: String,
        /// The repo in the project, which a project with one repo can leave out
        #[arg(long)]
        repo: Option<String>,
        /// The account the clone runs on, instead of the project's default one, its account property
        #[arg(long)]
        account: Option<String>,
        /// The clone whose last handoff the new one starts from, in any repo of the project, instead of the last one left in the repo
        #[arg(long, value_name = "HANDLE")]
        from: Option<Handle>,
        /// Run Claude Code's own terminal interface, which `cy attach` shows, instead of a headless clone
        #[arg(long)]
        interactive: bool,
        /// The first message to the clone, which a headless one needs
        prompt: Option<String>,
    },
    /// Send a clone its next message, once its turn has ended
    Send {
        /// The clone's handle, such as CT-0042 or ct-42
        handle: Handle,
        /// The next message to the clone
        message: String,
    },
    /// Show a clone with its repo, reason, branch, checkout, sessions and last hook events
    Show {
        /// The clone's handle, such as CT-0042 or ct-42
        handle: Handle,
    },
    /// End a clone for good, with its processes
    Stop {
        /// The clone's handle, such as CT-0042 or ct-42
        handle: Handle,
    },
}

#[derive(Debug, Subcommand)]
enum DecisionCommand {
    /// Add a decision that holds from now on, and print its number
    Add {
        /// The project it is about, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// The only repo of the project it is about, instead of all of them
        #[arg(long)]
        repo: Option<String>,
        /// What was decided, in a sentence that stands on its own
        text: String,
    },
    /// Accept a decision that a clone proposed, which ends the one it replaces
    Accept {
        /// The decision's project, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// The decision's number, such as D-3 or d-3
        number: Number,
    },
    /// Reject a proposed decision, or end one that holds
    Reject {
        /// The decision's project, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// The decision's number, such as D-3 or d-3
        number: Number,
    },
    /// Add a decision in place of another, for the same repo, and print its number
    Supersede {
        /// The decision's project, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// The number of the decision it replaces, such as D-3 or d-3
        number: Number,
        /// What was decided instead, in a sentence that stands on its own
        text: String,
    },
}

#[derive(Debug, Subcommand)]
enum DecisionsCommand {
    /// Accept, reject or edit each decision that a clone proposed or that was found in its session
    Review {
        /// The project, which a node with one project can leave out
        #[arg(long)]
        project: Option<String>,
        /// Accept them all without asking
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ProjectCommand {
    /// Add a project without a repo, or one with the git repo at a path or cloned from a URL, which is then scanned for the properties it proposes
    Add {
        /// The name of a project without a repo, a path in the repo's working tree (`.`, `..` or anything with a `/`) or the URL of a repo to clone
        project: PathBuf,
        /// The directory to clone a URL into, instead of the one `git clone` would make here
        directory: Option<PathBuf>,
        /// The name of the project, instead of the name of the repo's directory
        #[arg(long)]
        name: Option<String>,
        /// Set every property the scan proposes without asking
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove a project whose clones are all removed, with its repos and their rules, properties, decisions and scans, after asking; the repos' own directories stay
    Rm {
        /// The name of the project
        project: String,
        /// Remove it without asking
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PropCommand {
    /// Set a property of your profile, or of a project or a repo, and print what it is now
    Set {
        /// The property: install, test, lint, build, branch, account, allowed-accounts or attribution
        key: String,
        /// The value; allowed-accounts takes one or more
        #[arg(required = true)]
        values: Vec<String>,
        /// Set the property of this project instead
        #[arg(long)]
        project: Option<String>,
        /// Set the property of this repo in the project instead
        #[arg(long, requires = "project")]
        repo: Option<String>,
    },
    /// Remove a property from your profile, or from a project or a repo, and print what it falls back to
    Unset {
        /// The property: install, test, lint, build, branch, account, allowed-accounts or attribution
        key: String,
        /// Remove the property of this project instead
        #[arg(long)]
        project: Option<String>,
        /// Remove the property of this repo in the project instead
        #[arg(long, requires = "project")]
        repo: Option<String>,
    },
    /// Print every property with its value and the layer it comes from: yours, a project's on top of it, or a repo's on top of both
    Show {
        /// Add the properties of this project
        #[arg(long)]
        project: Option<String>,
        /// Add the properties of this repo in the project
        #[arg(long, requires = "project")]
        repo: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RepoCommand {
    /// Add the git repo at a path, or cloned from a URL, to a project, then scan it and ask about the properties the scan proposes
    Add {
        /// The project the repo goes into
        project: String,
        /// A path in the repo's working tree, or the URL of a repo to clone
        target: PathBuf,
        /// The directory to clone a URL into, instead of the one `git clone` would make here
        directory: Option<PathBuf>,
        /// The name of the repo in its project, instead of the name of its directory
        #[arg(long)]
        name: Option<String>,
        /// Set every property the scan proposes without asking
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove a repo whose clones are all removed from its project, with its rules, properties, decisions and scan, after asking; its own directory stays
    Rm {
        /// The project the repo is in
        project: String,
        /// The name of the repo in its project
        repo: String,
        /// Remove it without asking
        #[arg(long, short)]
        yes: bool,
    },
    /// Describe a git repo from its last commit and history: stack, commands, CI, code, licence, docs and agent files; nothing from the repo runs
    Scan {
        /// A path in the repo's working tree, or the URL of a repo, which is cloned into a temporary directory and removed afterwards
        target: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum RulesCommand {
    /// Open your rules in $VISUAL or $EDITOR, or a project's or a repo's, and save them once the editor ends
    Edit {
        /// Edit the rules of this project instead
        #[arg(long)]
        project: Option<String>,
        /// Edit the rules of this repo in the project instead
        #[arg(long, requires = "project")]
        repo: Option<String>,
    },
    /// Print the briefing a clone starts with, compiled from a repo's commands, the file with its last scan and your rules, a project's and a repo's, with the size of each in tokens
    Show {
        /// Add the rules of this project
        #[arg(long)]
        project: Option<String>,
        /// Add the rules of this repo in the project
        #[arg(long, requires = "project")]
        repo: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum UsageCommand {
    /// List the tool calls of the clones per tool and command or path, with the average result, the errors, the retries after an error and the denials
    Tools {
        /// How far back to count, such as 30m, 12h or 7d
        #[arg(long, default_value = "7d")]
        since: Period,
        /// Count only the clones of this project
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RpcCommand {
    /// Print the OpenRPC document of the API
    Schema,
}

pub fn run() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Account {
            command: AccountCommand::Add { name },
        } => account::add(&name),
        Command::Account {
            command: AccountCommand::Login { name },
        } => account::login(&name),
        Command::Accounts => account::list(),
        Command::Attach { handle } => attach::run(handle),
        Command::Clone { command } => return run_clone(command),
        Command::Clones => clone::list(),
        Command::Daemon => cloneyard_daemon::run(),
        Command::Decision { command } => run_decision(command),
        Command::Decisions {
            command: None,
            project,
            all,
        } => decision::list(project, all),
        Command::Decisions {
            command: Some(DecisionsCommand::Review { project, yes }),
            ..
        } => review::review(project, yes),
        Command::Holder {
            socket,
            spool,
            exit,
            cols,
            rows,
            command,
        } => {
            return holder::run(
                &socket,
                &spool,
                exit.as_deref(),
                Size { cols, rows },
                &command,
            );
        }
        Command::Hook { event } => return hook::run(&event),
        Command::Ping => ping::run(),
        Command::Project { command } => run_project(command),
        Command::Projects => project::list(),
        Command::Prop {
            command:
                PropCommand::Set {
                    key,
                    values,
                    project,
                    repo,
                },
        } => property::set(&key, values, project, repo),
        Command::Prop {
            command: PropCommand::Unset { key, project, repo },
        } => property::unset(&key, project, repo),
        Command::Prop {
            command: PropCommand::Show { project, repo },
        } => property::show(project, repo),
        Command::Repo { command } => run_repo(command),
        Command::Rpc {
            command: RpcCommand::Schema,
        } => rpc::schema(),
        Command::Rules {
            command: RulesCommand::Edit { project, repo },
        } => rules::edit(project, repo),
        Command::Rules {
            command: RulesCommand::Show { project, repo },
        } => rules::show(project, repo),
        Command::Sandbox { policy, command } => sandbox(&policy, &command),
        Command::Usage {
            command: None,
            since,
            project,
        } => usage::projects(since, project),
        Command::Usage {
            command: Some(UsageCommand::Tools { since, project }),
            ..
        } => usage::tools(since, project),
    };
    report(result)
}

/// Prints the error of a command that failed, and gives its exit code.
fn report(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            output::note(format_args!("error: {error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run_clone(command: CloneCommand) -> ExitCode {
    report(match command {
        CloneCommand::Rm { handles, force } => return clone::remove(handles, force),
        CloneCommand::Run {
            project,
            repo,
            account,
            from,
            interactive,
            prompt,
        } => clone::run(project, repo, account, from, interactive, prompt),
        CloneCommand::Send { handle, message } => clone::send(handle, message),
        CloneCommand::Show { handle } => clone::show(handle),
        CloneCommand::Stop { handle } => clone::stop(handle),
    })
}

fn run_decision(command: DecisionCommand) -> anyhow::Result<()> {
    match command {
        DecisionCommand::Add {
            project,
            repo,
            text,
        } => decision::add(project, repo, text),
        DecisionCommand::Accept { project, number } => decision::accept(project, number),
        DecisionCommand::Reject { project, number } => decision::reject(project, number),
        DecisionCommand::Supersede {
            project,
            number,
            text,
        } => decision::supersede(project, number, text),
    }
}

fn run_project(command: ProjectCommand) -> anyhow::Result<()> {
    match command {
        ProjectCommand::Add {
            project,
            directory,
            name,
            yes,
        } => project::add(&project, directory, name, yes),
        ProjectCommand::Rm { project, yes } => project::remove(&project, yes),
    }
}

fn run_repo(command: RepoCommand) -> anyhow::Result<()> {
    match command {
        RepoCommand::Add {
            project,
            target,
            directory,
            name,
            yes,
        } => repo::add(&project, &target, directory, name, yes),
        RepoCommand::Rm { project, repo, yes } => repo::remove(&project, &repo, yes),
        RepoCommand::Scan { target } => repo::scan(&target),
    }
}

fn sandbox(policy: &str, command: &[OsString]) -> anyhow::Result<()> {
    let (program, args) = command
        .split_first()
        .context("no program to run in the sandbox")?;
    Err(cloneyard_sandbox::enter(policy, program, args).into())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
