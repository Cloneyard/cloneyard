# A scan reads the last commit through git, never the working tree

A repo scan describes the files of `HEAD`'s tree, read through git plumbing: the git directory comes from `git rev-parse --absolute-git-dir`, and every other command runs as `git --git-dir=<dir>` with `-c core.fsmonitor=false -c core.hooksPath=/dev/null`, `GIT_NO_LAZY_FETCH=1`, an empty `GIT_ALLOW_PROTOCOL`, `GIT_OPTIONAL_LOCKS=0` and `GIT_TERMINAL_PROMPT=0`. Only `rev-parse`, `symbolic-ref`, `rev-list`, `ls-tree` and one `cat-file --batch` run. Symlinks and submodules are never read, a blob over 1 MiB is never read, and one with a NUL in its first 8,000 bytes is binary. `git rev-list --objects --no-walk --missing=print HEAD` runs before anything is read, and a missing object fails the scan with `FilesMissing` instead of a fetch. Nothing from the repo runs: a `Makefile` and a `justfile` are read as text, and neither `make` nor `just` starts. The cost is that uncommitted work isn't in a scan.

A URL is cloned by the CLI, with your git and credentials, as `git -c core.hooksPath=/dev/null clone --template= --filter=tree:0 --single-branch --no-tags` into a `scan-*` directory in `work/` in the data dir, which clones don't see, unlike `/tmp`, and which it removes afterwards, also after a failure and on Ctrl+C. The history needs the commits, and the checkout brings the trees and blobs of `HEAD` in one fetch.

A scan is kept under the repo's remote, so a repo added after its URL was scanned finds that scan; a repo in a project without a remote keeps its scan with itself, and a path in no project without a remote keeps none.

Measured on git 2.43:

- A repo's own config runs programs through `core.fsmonitor` on `status`, `diff` and `ls-files`, the `post-index-change` hook of `core.hooksPath` on `status`, and `gpg.program` on `git log` of a signed commit when `log.showSignature` is on. `rev-parse`, `rev-list` (with `--format` too), `ls-tree`, `cat-file` and `remote get-url` ran nothing.
- In a partial clone, reading a missing blob fetches it from the promisor remote, which runs `core.sshCommand` for an SSH origin. `-c protocol.allow=never` doesn't stop it when the repo sets `protocol.ssh.allow=always`; `GIT_NO_LAZY_FETCH=1` and an empty `GIT_ALLOW_PROTOCOL` each do.
- `core.worktree = /etc` makes `git rev-parse --show-toplevel` print `/etc`, while `--absolute-git-dir` still gives the repo's own git directory.
- A treeless clone of tokio (4,909 commits) took 6 s and 5 MB of `.git`, a full one 12 s and 20 MB, and a shallow one has no history. A server without `uploadpack.allowFilter` gives a full clone, with a warning, and exits with 0.

## Considered options

- **The working tree**: uncommitted work would be in the scan, but symlinks would need resolving inside the repo, `core.worktree` could point the scan anywhere, `target/` and `node_modules/` would count as code, and `git ls-files` for the ignore rules runs `core.fsmonitor`.
- **`-c protocol.allow=never` alone**: a repo that allows a protocol in its own config fetches all the same.
- **Only `GIT_NO_LAZY_FETCH`**: git releases without the 2024 security fixes don't know it, while `GIT_ALLOW_PROTOCOL` works on all of them.
- **`make -n` for the targets of a `Makefile`**: `$(shell …)` runs under `-n` too.
- **`tokei` for the lines and `askalono` for the licence**: both fail `cargo deny`, and `tokei`'s MPL-2.0 would go against [ADR 0006](0006-permissive-dependency-licences.md). A manifest's `license` field tells `-only` from `-or-later`, which a licence text can't.
- **A shallow clone of a URL**: it has one commit, so no history.
- **Scanning in the CLI**: another client would have to repeat the scan, and the daemon already takes paths; the CLI only clones, as [ADR 0009](0009-account-login-in-the-cli.md) has it do what needs your terminal and credentials.
- **A remote as a param of `repo.scan`**: a client could file a scan under a remote its files didn't come from, while the daemon reads it from the clone's own `origin`.

## Consequences

- A scan describes the last commit: a repo with uncommitted manifests or docs gets a scan of what it had before them.
- A sparse checkout of a partial clone fails with `FilesMissing` instead of giving a partial scan.
- `.mailmap` isn't read, as git would look for it in the daemon's working directory under `--git-dir`, so authors are distinct lowercased author emails.
- A scan's lists are capped, with the number each left out, so it stays at about 2,000 tokens as text; the result is JSON in the store, and old rows must keep parsing when fields are added.
- A `cy` killed with `kill -9` leaves its directory in `work/` until the daemon's next start clears it. Each `cy` with a directory there holds a shared lock on `work/`, and the daemon clears it only under an exclusive one, so a restart leaves a running scan and the rules open in an editor alone.
