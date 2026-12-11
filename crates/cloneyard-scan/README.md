# cloneyard-scan

A description of a git repo read from its last commit and its history, without running anything from the repo: the `repo.scan` of the daemon.

## Scope

- `scan`: finds the git directory of a path with `git rev-parse --absolute-git-dir` and reads everything else through `git --git-dir`, with `GIT_NO_LAZY_FETCH=1`, an empty `GIT_ALLOW_PROTOCOL`, `core.fsmonitor` off and `core.hooksPath` at `/dev/null`, using only `rev-parse`, `symbolic-ref`, `rev-list` and `ls-tree`.
- The commit at `HEAD`, its branch, and its history: the commits, the earliest author date, the distinct lowercased author emails and whether the repo is shallow. A repo without a commit gives a scan without files or history.
- `FilesMissing` when an object of `HEAD`'s tree isn't there, as in a partial clone without them, found with `git rev-list --missing=print` before anything is read.
- The files of `HEAD`'s tree read through one `git cat-file --batch`: symlinks and submodules are never read, nor a blob over 1 MiB, and one with a NUL in its first 8,000 bytes is binary.
- The stack: `Cargo.toml`, `composer.json`, `package.json`, `go.mod` and `pyproject.toml` at the top level and one directory down, each with its language, the version of it that it asks for, a workspace's members, and its direct dependencies without dev and path ones.
- The install, test, lint and build commands: those of a manifest's own tool, and the composer and `package.json` scripts, `justfile` recipes and `Makefile` targets whose names say their kind, read as text, each with the name of the script, recipe or target it runs.
- The CI: the workflows in `.github/workflows/`, `.forgejo/workflows/` and `.gitea/workflows/` with their names, events and jobs, the first line of each step's `run`, and the files of other CI services by name.
- Non-blank lines of code and source files per top-level directory, by the extensions of source languages.
- The licence: the `license` field of a top-level manifest as it is written, or else the licence a top-level licence file holds, matched against 11 common ones.
- The Markdown files outside dot-directories with their titles and `##` headings, a changelog's title only.
- Which of `CLAUDE.md`, `AGENTS.md` and `.claude/` the commit has at its top level.
- Every list capped, with the number left out, so a scan stays small.
- A file that doesn't parse is listed without details and never fails the scan.
- `text`: a scan as text, as `cy repo scan` prints it and a clone reads it, with `+N more` at the end of each capped list.

## Out of scope

- The working tree: uncommitted files aren't in a scan, and `core.worktree` changes nothing.
- `git log`, `status`, `diff` and `ls-files`, which run programs the repo's config names, and running anything from the repo.
- Where a scan is kept, which the daemon and `cloneyard-store` decide.
