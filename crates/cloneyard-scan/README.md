# cloneyard-scan

A description of a git repo read from its last commit and its history, without running anything from the repo: the `repo.scan` of the daemon.

## Scope

- `scan`: finds the git directory of a path with `git rev-parse --absolute-git-dir` and reads everything else through `git --git-dir`, with `GIT_NO_LAZY_FETCH=1`, an empty `GIT_ALLOW_PROTOCOL`, `core.fsmonitor` off and `core.hooksPath` at `/dev/null`, using only `rev-parse`, `symbolic-ref`, `rev-list` and `ls-tree`.
- The commit at `HEAD`, its branch, and its history: the commits, the earliest author date, the distinct lowercased author emails and whether the repo is shallow. A repo without a commit gives a scan without files or history.
- `FilesMissing` when an object of `HEAD`'s tree isn't there, as in a partial clone without them, found with `git rev-list --missing=print` before anything is read.
- Which of `CLAUDE.md`, `AGENTS.md` and `.claude/` the commit has at its top level.

## Out of scope

- The working tree: uncommitted files aren't in a scan, and `core.worktree` changes nothing.
- `git log`, `status`, `diff` and `ls-files`, which run programs the repo's config names, and running anything from the repo.
- Where a scan is kept, which the daemon and `cloneyard-store` decide.
