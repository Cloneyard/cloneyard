# Properties are typed keys, one row per layer, checked when written and skipped when read

A property is one row of the `property` table: the layer it belongs to, as a project id, a repo id or neither for the profile, a key and a value, with a unique index per layer and key. The keys are a closed list in `cloneyard-api`, each with the type of its value and the layers that can set it: the commands `install`, `test`, `lint` and `build`, `branch` and `attribution` on all three, `account` on the profile and a project, and `allowed-accounts` on a project alone, since the project is the privacy boundary and a repo's list would widen it. `property.set` checks the key, the layer and the value before it writes, and refuses each with an error of its own; the value column holds the text of a text key and a JSON array for a list key, so the change log carries the value as plain JSON. A row the daemon can't read, with a key it doesn't know, a value of the wrong type or a key on a layer that can't set it, is left out with a warning in the log, never failing a clone's start or `cy prop show`. A repo takes its project's value and a project the profile's unless it sets its own.

`branch` names a branch of the repo on this node, local first and then remote-tracking, which the daemon resolves to a commit with `git -C <repo> rev-parse --verify --quiet --end-of-options '<ref>^{commit}'` before a clone is recorded; the checkout is then a `git clone --shared --no-checkout` and `git switch --create <branch> <commit>`. Without the property a checkout starts from the repo's `HEAD`, as [ADR 0011](0011-clone-checkout-with-git-clone-shared.md) says.

`attribution` is `on` or `off`. `off` puts empty texts for commits and pull requests, and no link to the session, in the `--settings` of the clone's `claude`; `on` puts nothing there, so that a project or a repo can undo an `off` above it.

Measured on git 2.43.0:

- `git clone --shared --branch=<name>` sees only the repo's local branches: `origin/main`, or a branch the repo has only as remote-tracking, fails with exit 128 and "remote branch not found".
- It takes a tag too, on a detached `HEAD`, and a name that starts with `-` as a branch name, not an option.
- `git switch --create <branch> <commit>` in a `--no-checkout` shared clone works with the commit of the repo's `origin/main`, which no ref of the checkout reaches, through the alternates, with a clean `status` and `fsck` and no upstream.
- `git switch --create <branch> origin/main` in the checkout starts from the repo's local `main`, as `origin` there is the repo, not its remote.
- `rev-parse --verify --quiet` exits 0 with the commit for a ref the repo has and 1 with no output for one it doesn't, in a few milliseconds.
- `refs/remotes/origin/HEAD` exists in a repo that was cloned and is missing in one made with `git init`.
- git writes its messages in the daemon's locale.

Measured on Claude Code 2.1.323:

- It asks for its attribution in a message at the start of a session. With a rule against it in the briefing's wording, 6 of 6 headless runs on Haiku added the `Co-Authored-By` line all the same, and with empty texts in `--settings` 0 of 6.
- The texts in `--settings` win over those in the checkout's `.claude/settings.json`.
- A session resumed with empty texts is told to add no attribution from then on.

## Considered options

- **Columns on `project` and `repo`**: a migration for every new key, and no place for the profile's values.
- **One JSON document per layer**: two nodes that set different keys of the same layer would overwrite each other in sync.
- **A TOML file**: the node keeps what belongs to its projects in its database, and an export can write a file later.
- **Keys left open, any name taken**: a typo would be kept and nothing would use it; an unknown key is refused with the known ones instead.
- **`key` as the `Key` type in the params**: an unknown key would be serde's invalid params, without the known keys in its data.
- **A row the daemon can't read failing the start**: a property written by a newer version, or by hand, would stop every clone of its repo.
- **Every key on every layer**: a repo's `allowed-accounts` would widen its project's, and a repo's `account` would pick an account per repo where a project is the unit that has one.
- **`git clone --branch` with the property's value**: it can't take a remote-tracking branch, and a missing branch would fail after the clone is recorded, with git's message in the daemon's locale.
- **The remote's default branch as the fallback**: a repo made with `git init` has none, and every clone would start somewhere else than today.
- **Tags and other revisions as `branch`**: the property names a branch, and a clone's branch is created from it.
- **Checking `branch` against the repos when it is set**: a project's or the profile's value covers repos that may not have the branch, and a repo can be on another node.
- **A rule against attribution in every briefing**: most clones add the line anyway, and those that don't explain it in their answers, which a handoff passes on as an open question.
- **`on` passing Claude Code's own texts**: it would win over a repo that has texts of its own, or none.
- **`"attribution": false` in `--settings`**: older versions of Claude Code refuse it.

## Consequences

- A start from `main` is the repo's `main` as the node has it, and from `origin/main` the state of the last fetch; Cloneyard fetches neither.
- A profile's `branch` refuses every clone in a repo without that branch until the repo or its project sets its own.
- Accounts are kept by name in `account` and `allowed-accounts`, and the names dangle once accounts can be renamed or removed; `clone.run` refuses a name no account has.
- `allowed-accounts` is checked when a clone starts, not when it resumes, so a clone already running on an account the list has since dropped goes on.
- Two nodes that set the same key of the same layer before a sync each have a row, which the unique index refuses on the other side, as with rules.
- A new key is a variant of `Key` with its type and layers, and no migration.
- The `attribution` test of `tools/spike` fails once empty texts in `--settings` leave any of Claude Code's or the checkout's.
