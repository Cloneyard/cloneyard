# Changelog

All notable changes to Cloneyard will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- The `cloneyard` binary and its short alias `cy`, which print their version with `--version` ([#1](https://github.com/Cloneyard/cloneyard/issues/1)).
- `cy daemon` runs one daemon per node in the foreground, on a Unix socket in `$XDG_RUNTIME_DIR/cloneyard/` ([#2](https://github.com/Cloneyard/cloneyard/issues/2)).
- `cy ping` prints the daemon's version, the node id and the round trip ([#2](https://github.com/Cloneyard/cloneyard/issues/2), [#3](https://github.com/Cloneyard/cloneyard/issues/3)).
- `node.toml` in `$XDG_CONFIG_HOME/cloneyard/` sets the daemon's log level, which `RUST_LOG` overrides ([#2](https://github.com/Cloneyard/cloneyard/issues/2)).
- The node database in `$XDG_DATA_HOME/cloneyard/`, backed up before it is migrated ([#3](https://github.com/Cloneyard/cloneyard/issues/3)).
- `cy rpc schema` prints the OpenRPC document of the API ([#4](https://github.com/Cloneyard/cloneyard/issues/4)).
- `cy project add <path>` adds a git repo as a project, and `cy projects` lists the projects with their paths ([#25](https://github.com/Cloneyard/cloneyard/issues/25)).
- The API's methods have errors of their own, with codes from 1000 and their fields as data ([#25](https://github.com/Cloneyard/cloneyard/issues/25)).
- `cy account add <name>` logs in to Claude Code in a config directory of its own and adds it as an account, and `cy accounts` lists the accounts ([#29](https://github.com/Cloneyard/cloneyard/issues/29)).
- `cy clone run --project <p> --account <a> "<prompt>"` runs Claude Code headless in a checkout of its own, and `cy clones`, `cy clone show` and `cy clone stop` list, show and end clones ([#30](https://github.com/Cloneyard/cloneyard/issues/30)).
- Clones run in a sandbox of Landlock and seccomp, which hides your secrets, the data directory and the repos from them, lets them write only in their own directory and keeps them off Unix sockets ([#31](https://github.com/Cloneyard/cloneyard/issues/31)).
- `unsandboxed = true` in `node.toml` runs clones without the sandbox, which they need on a kernel without Landlock, and `cy clones` marks them `unsandboxed` ([#31](https://github.com/Cloneyard/cloneyard/issues/31)).
- Clones report their Claude Code hooks through a spool in their own directory, which the daemon reads in order, also after it was down, and `cy clone show` lists their last 10 events ([#32](https://github.com/Cloneyard/cloneyard/issues/32)).
- A running clone is `blocked` while it waits for a permission and `idle` once its turn ends, as its hooks say ([#32](https://github.com/Cloneyard/cloneyard/issues/32)).
- Clones send Claude Code's OpenTelemetry to the daemon, which receives it on `127.0.0.1` with a token for each clone, and `cy clones` and `cy clone show` print the tokens and cost of each clone and session ([#33](https://github.com/Cloneyard/cloneyard/issues/33)).
- `[telemetry] port` in `node.toml` sets the port of that receiver, 7318 by default ([#33](https://github.com/Cloneyard/cloneyard/issues/33)).
- `cy usage tools` lists the tool calls of the clones per tool and command or file, with the average result in tokens, the errors, the retries after an error and the denials, over `--since` and for one `--project` ([#34](https://github.com/Cloneyard/cloneyard/issues/34)).
- `cy clone send <handle> "<message>"` sends a headless clone its next message: the clone is `idle` after an answer and `error` after a failed turn, and takes messages until `cy clone stop` ends it for good ([#35](https://github.com/Cloneyard/cloneyard/issues/35)).
- Clones outlive a restart of the daemon: an idle clone stays `idle` and starts again on its session at its next message, one in a turn is `error` with the reason, and the daemon ends the clone processes that a killed daemon left running ([#35](https://github.com/Cloneyard/cloneyard/issues/35)).
- `cy clone run --interactive` runs Claude Code's own terminal interface in a holder of Cloneyard's own, in the clone's checkout and sandbox, with the prompt optional, and its state follows what Claude Code reports to the terminal ([#36](https://github.com/Cloneyard/cloneyard/issues/36)).
- `cy attach <handle>` shows an interactive clone in your terminal, starting it again when it has no process, and Ctrl+] detaches; `cy clone send` pastes a message into it ([#36](https://github.com/Cloneyard/cloneyard/issues/36)).
- Interactive clones outlive a restart or an upgrade of the daemon, each holder in a systemd user scope of its own, and the next daemon takes them over, also in a turn ([#37](https://github.com/Cloneyard/cloneyard/issues/37)).
- `cy attach` waits for a daemon that went away and attaches again once it is back ([#37](https://github.com/Cloneyard/cloneyard/issues/37)).
- `cy project add <name>` adds a project without a repo and `cy repo add <project> <path>` adds a git repo to it, so a project can hold several repos ([#53](https://github.com/Cloneyard/cloneyard/issues/53)).
- `cy projects` lists each repo with its remote, the host and path of its `origin`, and a second checkout of a remote is refused as the repo it already is ([#53](https://github.com/Cloneyard/cloneyard/issues/53)).
- `cy clone run --repo <r>` picks the repo a clone works on, which a project with one repo can leave out, and `cy clones` and `cy clone show` name it ([#53](https://github.com/Cloneyard/cloneyard/issues/53)).
- `cy repo scan <path|url>` prints a repo's stack, commands, CI, lines of code, licence, history, docs and agent files from its last commit, without running anything from it, and the daemon keeps the last scan under the repo's remote ([#55](https://github.com/Cloneyard/cloneyard/issues/55)).
- `cy repo scan` of a URL clones the repo into a temporary directory with your git and removes it afterwards ([#55](https://github.com/Cloneyard/cloneyard/issues/55)).
- `cy rules edit` opens your rules, a project's or a repo's in `$VISUAL` or `$EDITOR`, and `cy rules show` prints the briefing they compile to with the size of each layer, warning over a budget of 2,000 tokens ([#54](https://github.com/Cloneyard/cloneyard/issues/54)).
- Every clone starts with its briefing as an appended system prompt, from a file outside its checkout that it reads and can't write, and a resumed clone keeps the rules of its session's first start until a compaction ([#54](https://github.com/Cloneyard/cloneyard/issues/54)).
- `cy prop set`, `cy prop unset` and `cy prop show` set, remove and show the properties of your profile, a project or a repo, where a repo takes its project's value and a project yours unless it sets its own ([#56](https://github.com/Cloneyard/cloneyard/issues/56)).
- `cy clone run` without `--account` runs on the `account` property, and a project's `allowed-accounts` refuses every other account ([#56](https://github.com/Cloneyard/cloneyard/issues/56)).
- The `branch` property names the local or remote-tracking branch of the repo that a clone's branch starts from ([#56](https://github.com/Cloneyard/cloneyard/issues/56)).
- A repo's `install`, `test`, `lint` and `build` properties reach its clones in a section of the briefing before the rules ([#56](https://github.com/Cloneyard/cloneyard/issues/56)).
- `cy project add` and `cy repo add` take a URL, which `cy` clones with your git after it checks what the daemon would refuse ([#57](https://github.com/Cloneyard/cloneyard/issues/57)).
- A repo you add is scanned, and its scan proposes the repo's `install`, `test`, `lint`, `build` and `branch`, which `cy` asks about in a terminal and `--yes` takes ([#57](https://github.com/Cloneyard/cloneyard/issues/57)).
- A clone reads its repo's last scan from a file its briefing names, and `cy rules show` prints that section's size ([#57](https://github.com/Cloneyard/cloneyard/issues/57)).
- When a clone's session ends or is compacted, a short turn of Haiku on the clone's account writes its handoff: what is done, in progress and next, and the questions still open, which `cy clone show` prints ([#58](https://github.com/Cloneyard/cloneyard/issues/58)).
- A new clone starts from the last handoff in its repo, at the end of its briefing, where `cy rules show` prints it with its size, and what is still open goes on from handoff to handoff ([#58](https://github.com/Cloneyard/cloneyard/issues/58)).
- `cy clone run --from <handle>` starts a clone from the last handoff of the clone you name, in any repo of the project ([#58](https://github.com/Cloneyard/cloneyard/issues/58)).
- The hook event of a `Bash` call keeps what its command printed, up to 1,000 characters each of stdout and stderr ([#58](https://github.com/Cloneyard/cloneyard/issues/58)).
- `cy decision add "…"` records what you settled in a project or, with `--repo`, in one repo, `cy decision supersede` replaces a decision, and `cy decisions` lists those that hold ([#59](https://github.com/Cloneyard/cloneyard/issues/59)).
- A new clone starts with the decisions that hold for its project and repo in its briefing, and reads all of the project's from a file when the briefing leaves some out ([#59](https://github.com/Cloneyard/cloneyard/issues/59)).
- A clone proposes a decision with `cy decision add` when you tell it how something is done from now on, and later clones get it once you run `cy decision accept` ([#59](https://github.com/Cloneyard/cloneyard/issues/59)).
- The decisions and the handoff in a briefing share 1,000 tokens, at least 500 for each, which `cy rules show` prints on lines of their own ([#59](https://github.com/Cloneyard/cloneyard/issues/59)).
- When a clone's session ends or is compacted, a second short turn of Haiku looks through it for what you settled in your own words and proposes it as a decision with that quote ([#60](https://github.com/Cloneyard/cloneyard/issues/60)).
- `cy decisions review` asks about each proposed decision, to accept, reject, edit or skip it, `--yes` accepts them all, and a search that failed is tried again ([#60](https://github.com/Cloneyard/cloneyard/issues/60)).
- `cy usage` prints the tokens and the cost of each project over `--since`: its clones, their handoffs and the searches for decisions ([#60](https://github.com/Cloneyard/cloneyard/issues/60)).
- `cy clone rm <handle>...` deletes the files of clones that have ended and takes them off `cy clones`, while their usage, handoffs and decisions stay; a clone with commits or files that are nowhere else needs `--force` ([#96](https://github.com/Cloneyard/cloneyard/issues/96)).
- Clones open only seven devices instead of all of `/dev`, such as `/dev/null`, `/dev/urandom` and `/dev/shm` ([#92](https://github.com/Cloneyard/cloneyard/issues/92)).
- `[sandbox] devices` in `node.toml` lets clones open more, such as `/dev/kvm` ([#92](https://github.com/Cloneyard/cloneyard/issues/92)).
- Clones can't read more of the keys and logins in your home, such as `~/.pgpass`, browser profiles, the logins of other agents and shell histories ([#94](https://github.com/Cloneyard/cloneyard/issues/94)).
- `[sandbox] hidden` in `node.toml` hides paths of your own from clones, such as the directory with all your projects ([#94](https://github.com/Cloneyard/cloneyard/issues/94)).
- The daemon drops hook events and telemetry after 30 days, or as many as `[retention] days` in `node.toml` says, while `cy clones` and `cy usage` go on counting their tokens and cost ([#97](https://github.com/Cloneyard/cloneyard/issues/97)).
- Clones don't get the variables of the daemon that are named like a secret, such as `GITHUB_TOKEN` or `AWS_SECRET_ACCESS_KEY`, and the daemon logs their names at its start ([#95](https://github.com/Cloneyard/cloneyard/issues/95)).
- `[sandbox] env` in `node.toml` names the ones that clones get anyway ([#95](https://github.com/Cloneyard/cloneyard/issues/95)).
- `cy prop set attribution off` keeps Claude Code's `Co-Authored-By` line and its link out of the commits and pull requests of clones ([#117](https://github.com/Cloneyard/cloneyard/issues/117)).
- `cy account login <name>` logs in to an account again once its login has run out, and its clones go on at their next message ([#119](https://github.com/Cloneyard/cloneyard/issues/119)).
- `cy clone show` names that command when a headless clone's last turn failed for its login ([#119](https://github.com/Cloneyard/cloneyard/issues/119)).
- `cy project rm <project>` and `cy repo rm <project> <repo>` remove a project or a repo that has no clones left, after saying what goes and asking, and its usage still counts ([#118](https://github.com/Cloneyard/cloneyard/issues/118)).

### Fixed

- A FIFO in a clone's spool no longer hangs the daemon, and a link there no longer makes it read or delete files elsewhere ([#70](https://github.com/Cloneyard/cloneyard/issues/70)).
- `git commit` and `git tag` in a sandboxed clone no longer fail when your git config signs them, and leave the commit or tag unsigned ([#74](https://github.com/Cloneyard/cloneyard/issues/74)).
- `cy repo scan` of a URL no longer reports a failed `git clone` after Ctrl+C, and says that it was interrupted.
- `cy clone show`, `cy usage tools`, the errors of `cy clone run`, `cy clone send` and `cy attach`, and the daemon's log print the texts that a clone chose without control characters.
- A line without an end from a headless clone no longer fills the daemon's memory: the daemon skips a line over 16 MiB and logs it.
- The terminal states of an interactive clone no longer land in another directory when a link takes the place of its spool.
- A FIFO or a link in place of an account's `.claude.json` no longer hangs the daemon or has it copy another file there: the clone doesn't start and the error names the file.
- A temporary file left next to an account's `.claude.json` no longer keeps the account's clones from starting.
- What a clone writes to `objects/info/alternates` in its checkout no longer changes what it can read, and a FIFO there no longer hangs the daemon.
- A running clone no longer loses its repo's scan when another clone of the repo starts, and reads the newer one ([#84](https://github.com/Cloneyard/cloneyard/issues/84)).
- An interactive clone that waits at one of Claude Code's start-up dialogs is `blocked` instead of `working` ([#86](https://github.com/Cloneyard/cloneyard/issues/86)).
- An interactive clone no longer stops at the dialog that offers the Claude in Chrome extension: it starts with `--no-chrome` ([#86](https://github.com/Cloneyard/cloneyard/issues/86)).
- `cy clones` no longer times out on a node with hundreds of clones and tens of thousands of model requests ([#88](https://github.com/Cloneyard/cloneyard/issues/88)).
- A number out of range in a clone's telemetry no longer makes `cy clones`, `cy clone show`, `cy clone stop`, `cy usage` and `cy usage tools` fail or keeps the daemon from starting ([#90](https://github.com/Cloneyard/cloneyard/issues/90)).
- `cy repo scan` of a URL and `cy rules edit` keep their files in the data directory instead of `/tmp`, where every clone may write, and the next start of the daemon removes what a killed `cy` left there ([#91](https://github.com/Cloneyard/cloneyard/issues/91)).
- `cy rules edit` no longer leaves its file behind when Ctrl+C ends the editor ([#91](https://github.com/Cloneyard/cloneyard/issues/91)).
- `cy project add`, `cy repo add` and `cy repo scan` of a repo that git can't read print git's message, and no longer say that the path is not in a git working tree ([#100](https://github.com/Cloneyard/cloneyard/issues/100)).
- The states in `cy clones` stay up to date while the daemon records a backlog of another clone's hook events, and the daemon starts sooner after such a backlog ([#98](https://github.com/Cloneyard/cloneyard/issues/98)).
- Many idle connections to the telemetry port no longer keep `cy` from the daemon, which closes the oldest one beyond 256 ([#93](https://github.com/Cloneyard/cloneyard/issues/93)).
- Gradle and Maven no longer fail in a clone, where their homes are in the clones' caches ([#94](https://github.com/Cloneyard/cloneyard/issues/94)).
- Commands no longer panic when nobody reads the rest of their output, as in `cy usage tools | head`: they end their work in silence, and a write that fails, as on a full disk, is an ordinary error ([#116](https://github.com/Cloneyard/cloneyard/issues/116)).
- A clone asked to go on from another repo's handoff does its own repo's part instead of stopping because the code isn't there ([#115](https://github.com/Cloneyard/cloneyard/issues/115)).

[Unreleased]: https://github.com/Cloneyard/cloneyard/commits/master
