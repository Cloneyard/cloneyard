# Cloneyard

Cloneyard is a platform for orchestrating coding agents: every client talks to a daemon on a node through one API.

## Language

**Node**:
One Cloneyard installation with its own settings, data and id; usually one per machine.
_Avoid_: machine, host, server

**Daemon**:
The long-running Cloneyard process on a node, which clients reach only through its API.
_Avoid_: server, service, core

**Project**:
A group of repos worked on together, which share rules and properties and one privacy boundary; a single repository is a project with one repo.
_Avoid_: workspace, system, monorepo

**Repo**:
A git repository that belongs to exactly one project; it stays the same repo when its remote or its path on a node changes.
_Avoid_: repository, clone, checkout

**Remote**:
The host and path of the server a repo is cloned from, such as `github.com/Cloneyard/cloneyard`, the same over SSH and HTTPS; no two repos have the same remote, and a repo cloned from a path on a machine has none.
_Avoid_: remote URL, origin, upstream

**Scan**:
A description of a repo read from its last commit and its history without running anything from it; a repo keeps its last scan, which its clones read.
_Avoid_: analysis, audit, index

**Restricted project**:
A project whose data never leaves its node, except through a manual export.
_Avoid_: private project, company project, offline project

**Change log**:
A node's ordered record of each change it makes to data that changes over time, such as projects and repos, which sync sends to the hub. Data that is only ever added to, such as telemetry, is not in it.
_Avoid_: journal, history, audit log

**Account**:
Who Cloneyard's agents run as at a provider, such as a Claude subscription; on each node its login lives in a directory of its own, such as Claude Code's config directory.
_Avoid_: login

**Provider**:
The coding agent CLI that an account logs in to and Cloneyard runs, such as Claude Code.
_Avoid_: runtime, harness, backend

**Clone**:
A coding agent that Cloneyard runs on an account, in a checkout of its own, and that you talk to; it stays the same clone across the sessions it goes through.
_Avoid_: job, worker, instance

**Session**:
The provider's unit of a clone's work under one id, such as a Claude Code session, which its transcript, hooks and telemetry carry; clearing or forking in the provider starts a new session of the same clone.
_Avoid_: conversation, thread, run

**Handle**:
A clone's short name on its node, such as `CT-0042`, for typing; another node can give out the same one, so only the clone's id names it everywhere.
_Avoid_: id, number, ticket

**Checkout**:
A clone's own copy of a repo, on a branch of its own, which the clone may change while the repo stays as it was.
_Avoid_: worktree, working copy, clone

**Headless**:
The mode of a clone that runs from a prompt without a terminal and reports its state through its output; the other mode is interactive.
_Avoid_: background, batch, job

**Interactive**:
The mode of a clone that runs its provider's own terminal interface, which you can attach to and type into, and that reports its state through that terminal; the other mode is headless.
_Avoid_: foreground, live, TUI

**Holder**:
The process on a node that keeps an interactive clone's terminal, outside its sandbox, while terminals attach to it and detach and daemons stop and start.
_Avoid_: multiplexer, supervisor, PTY

**Sandbox**:
The boundary a clone runs in, which limits what it reads, writes and reaches on its node; a clone outside it is unsandboxed.
_Avoid_: jail, container, isolation

**Hook event**:
What one hook of a clone's provider reports, such as a tool call, a permission prompt or the end of a turn; a clone's hook events keep the order they ran in.
_Avoid_: hook, callback, notification

**Spool**:
The directory in a clone's own one where its hook events, and the states an interactive clone's terminal reports, wait for the daemon, with the decisions it proposes, a file each, until the daemon records them.
_Avoid_: queue, inbox, outbox

**Retention**:
How long a node keeps the hook events and telemetry of its clones, whose usage stays after they go.
_Avoid_: expiry, cleanup, pruning

**Usage**:
The tokens that a clone, a session or a turn that Cloneyard runs itself, such as a handoff's, took from the model, and their cost, as the provider reports them; on a subscription, the cost is an estimate at API prices.
_Avoid_: consumption, spend, billing

**Tool call**:
A clone's request to run one of its provider's tools, such as a shell command or a file read, which the clone's permissions allow or deny; one that runs succeeds or fails.
_Avoid_: tool use, invocation, action

**Turn**:
A clone's work on one message, from the message to the result its provider reports; a clone takes its next message only once its turn has ended.
_Avoid_: step, run, request

**Profile**:
What is yours in every project, as opposed to a project's or a repo's: your rules and properties.
_Avoid_: global, user settings

**Rules**:
Text you give Cloneyard for its clones to follow, in three layers: your profile's, a project's and a repo's.
_Avoid_: instructions, prompt

**Decision**:
What was settled in a project, in one sentence that its later clones keep to; you add one or accept one that a clone proposed or Cloneyard found in a session, and it holds until another supersedes it or you reject it.
_Avoid_: rule, choice, convention

**Property**:
A named value of your profile, a project or a repo that clones use, such as a repo's test command or a project's default account; a repo takes its project's value and a project your profile's unless it sets its own.
_Avoid_: config, setting, option

**Briefing**:
The text a clone starts with, which the daemon compiles from its repo's commands, the rules of the profile, the clone's project and its repo, the decisions that hold there, and the handoff the clone starts from.
_Avoid_: context, system prompt

**Handoff**:
What a session leaves for the next clone once it ends or is compacted: what is done, in progress and next, and which questions are open, with all that is still open from the handoff before it.
_Avoid_: summary, notes, memory
