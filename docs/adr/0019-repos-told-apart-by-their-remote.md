# Repos are told apart by the host and path of their origin

A repo's remote is its `origin` as `git remote get-url origin` gives it, with `insteadOf` applied, cut down to its host, lowercased, and its path: no scheme, user, password or token, port, trailing `/` or `.git`. So `git@github.com:Cloneyard/cloneyard.git` and `https://github.com/Cloneyard/cloneyard` are both `github.com/Cloneyard/cloneyard`. Only that form is stored, as the repo's `remote_url`, and no two repos have the same one, so a second checkout of a remote is refused as the repo it already is. An origin that is a local path or a `file://` URL gives no remote, and a repo without one is told apart from others only by its path on the node. Repos added before remotes were recorded get theirs when the daemon next starts.

## Considered options

- **The URL as configured**: the SSH and HTTPS URLs of one remote would be two repos, and a token in an HTTPS URL would go into the change log and on to the hub.
- **The root commit**: forks and repos made from one template share it, and a repo without a commit has none.
- **The path on the node**: it differs per machine, so another node couldn't recognize the repo, and a linked worktree or a second clone has a path of its own.
- **Every remote of the repo**: a fork also has its `upstream`, which is another repo's `origin`.
- **Keeping the port**: `ssh://git@gitlab.example.com:2222/crm/backend.git` wouldn't match its HTTPS form.
- **Lowercasing the path**: hosts differ in whether paths ignore case, and a refusal you can't get around is worse than a duplicate you can.
- **`remote.origin.url` from the config instead of `get-url`**: a shorthand such as `gh:` from `insteadOf` would be taken for a host.

## Consequences

- A remote stays as it was recorded when `origin` changes later.
- Two git services on one host that differ only by port count as one remote.
- Forms of one remote that differ in more than scheme, user, port and `.git`, such as Azure DevOps' SSH and HTTPS paths, don't match.
- git reports a missing `origin` with exit code 2 and a message in the user's language, so only the code is read.
