# A removed clone keeps its row and loses its files

`clone.remove`, which `cy clone rm` calls, deletes the directory of a clone that has ended, `clones/<id>` in the data dir, and its briefing. The clone's row stays and gets the time in `removed_at`, since its sessions, telemetry, hook events, handoffs and decisions lead to it, and `cy usage` goes on counting them. The change log has that as an `upsert`. The list of clones and the lookup by handle leave a removed clone out, so it is unknown to every method but `clone.run`, which still takes its handoff in `from`. Its handle isn't given out again.

The daemon holds the clone's lock for the whole removal. It takes what the spool still holds, looks for work, marks the row and then deletes the files. It builds the path from the data dir and the clone's id and makes directories writable, without following a link, when the first try is denied. A daemon that was cut after the mark deletes the rest at its next start, before it reads the spools.

**What counts as work.** Without `force`, a clone is refused while its checkout has something that is nowhere else: files that are changed or new, and commits on any ref that neither the repo's refs nor the checkout's own remote-tracking refs have. So a commit that was pushed or that the repo has fetched counts as saved. Ignored files go without a word. When git can't tell, the clone is refused too.

**How it looks.** The checkout's `.git` is the clone's, and its config can name programs that git runs, such as a `filter`. So git runs there in a sandbox like the clone's, without the account's directory, the caches and `/tmp`, and with `PATH`, `HOME` and `XDG_CONFIG_HOME` alone. The repo's commits come from a `git rev-list` in the repo, outside the sandbox, and go to the one in the checkout on stdin. Each git has 60 s. A kernel without Landlock has no sandbox, so there git looks only at a clone that ran unsandboxed.

**The turns that Cloneyard runs itself**, for handoffs ([ADR 0024](0024-a-handoff-is-written-by-a-turn-of-its-own.md)) and decisions ([ADR 0026](0026-decisions-are-looked-for-by-a-turn-of-their-own.md)), run in `turns` in the data dir instead of the clone's directory, so a clone can go while one is due.

## Measured

On git 2.43, kernel 7.0 and Claude Code 2.1.323:

| The checkout | Files | Commits not in the repo's refs | The same, less its remote-tracking refs |
| --- | --- | --- | --- |
| clean | 0 | 0 | 0 |
| one file changed, one new, one ignored | 2 | 0 | 0 |
| two commits | 0 | 2 | 2 |
| a commit on another branch, on a detached `HEAD` or on a tag alone | 0 | 1 | 1 |
| a stash | 0 | 2 | 2 |
| a commit that the repo fetched | 0 | 0 | 0 |
| a commit that was squash-merged into the repo | 0 | 1 | 1 |
| a commit that was pushed to a remote | 0 | 1 | 0 |
| nothing done, and the repo amended the commit it started from | 0 | 1 | 0 |
| `.git` deleted, its config broken, or the repo gone | git fails | git fails | git fails |

- On a repo with 7,677 files and 3,605 refs, reading the repo's refs took up to 0.08 s, `git status` up to 0.19 s and counting the commits 0.02 s.
- `cy clone rm` of an interactive clone with 3 GB in 12,000 ignored files took 0.5 s, with the files in the page cache.
- With `--not` before `--stdin`, `git rev-list` counted commits that the repo has, so `--stdin` comes first.
- Three of three turns of Haiku in an empty directory of their own answered, also when it was deleted a second after the start, and none left a file or an entry in the account's `.claude.json`.
- A clone that was stopped and removed at once still got its handoff, which the next clone started from, and its decision was found.

## Considered options

- **Deleting the row**: ten foreign keys lead to it, and the project's usage would shrink with every clone.
- **A `removed` state that `cy clone show` still prints**: every client would have to leave such clones out, and what it could show is in the usage, the handoffs and the decisions.
- **Deleting first and marking then**: a crash in between leaves a clone on the list with half a checkout, which no check can read.
- **Every commit that the repo doesn't have counts**: a clone that did nothing is refused once you amend the commit it started from, and one whose branch is on GitHub always is.
- **Git outside the sandbox, with every program in the config turned off**: git has no option that leaves out each `filter` of a config it reads.
- **Waiting for a handoff that is due**: it takes up to a minute, and a search for decisions waits for as long as the account is busy.
- **Several handles in one request**: a loop in `cy` does it, and each clone gets its own error.

## Consequences

- A branch that was squash-merged and never pushed needs `force`, as its commits are in no ref.
- So does a clone that did nothing but started from a remote-tracking branch that was rewritten since and fetched.
- The clone writes the `.git` that is asked, so it can hide its own work, and nobody else's.
- Uncommitted files in a second worktree that the clone made aren't seen; its commits are.
- A process that outlived its clone can put a file back during the deletion, and the next start deletes it.
- The session's transcript stays in the account's directory, and so does the checkout's entry in its `.claude.json`, 1–2 KB for each clone.
- Removing a clone frees none of its rows; its hook events and telemetry go with their age, as [ADR 0028](0028-events-go-after-30-days-and-their-usage-stays-per-day.md) says.
