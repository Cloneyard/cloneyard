# cloneyard-daemon

The `cloneyard daemon` process on a node: it reads the node's settings, holds the single-instance locks, opens the node's database and serves the API on a Unix socket.

## Scope

- The settings in `$XDG_CONFIG_HOME/cloneyard/node.toml`, or `~/.config/cloneyard/node.toml`; a missing file means the defaults.
- The runtime dir `$XDG_RUNTIME_DIR/cloneyard/`, mode 0700, with `daemon.sock`, `daemon.lock`, `processes/`, a record per running clone process, and `holders/`, mode 0700, with the socket of each interactive clone's holder, named by the clone's handle, as a path with its ULID would pass the 108 bytes of a socket address under a deep runtime dir.
- The data dir `$XDG_DATA_HOME/cloneyard/`, or `~/.local/share/cloneyard/`, mode 0700, with `cloneyard.db`, `cloneyard.lock`, `backups/`, `clones/<id>/`, each clone's own directory with its checkout and its spool, and `caches/`, which the clones share.
- The `system.*`, `project.*`, `account.*`, `clone.*` and `usage.*` methods and `rpc.discover`, registered through their types in `cloneyard-api` on the node's id and database, which the handlers share; `system.ping` answers with the node id, and `rpc.discover` with the OpenRPC document.
- `project.add` takes the repo at the top level that `git rev-parse --show-toplevel` finds for the path, with symlinks resolved, so it needs `git` on its `PATH`.
- `account.add` records an account with its directory, with symlinks resolved; it never runs the provider, since the login in the directory is the CLI's.
- `clone.run` records the clone, makes its checkout with `git clone --shared` and `git switch --create`, and starts the headless `claude` there in a process group of its own, so it needs `claude` on its `PATH`. It starts `claude` in the sandbox, through `/proc/self/exe sandbox`: the clone can't read the secrets in the home, the data dir or the node's accounts and repos, apart from its own directory, its account's, the objects its checkout borrows and the daemon's own binary, and writes only there, in `caches/`, `/tmp` and `/dev`. On a kernel without Landlock it refuses with `NoSandbox`, unless `node.toml` says `unsandboxed = true`, which starts clones without the sandbox. A task per clone reads its stream-json and records its sessions and its state: a `result` leaves the clone `idle`, or `error` with its reason, and the process stays, with its stdin open. A process that ends in a turn leaves the clone `error`, and one that ends between turns leaves its state as it is. `clone.run` starts a headless clone unless its `mode` is `interactive`, and refuses a headless one without a prompt with `NoPrompt`. For an interactive clone it marks the checkout as trusted in the account's `.claude.json` and starts `/proc/self/exe holder` in a process group of its own, with the sandboxed `claude` as its program on a 120x40 PTY, with the environment, spool and telemetry token of a headless clone, and the clone has started once the holder says it listens on its socket. When the holder ends with `claude`, the clone is `done` after exit code 0, which `/exit` gives, and otherwise its turn is cut with how `claude` ended.
- Hook events: `claude` gets a hook for each event that runs the daemon's own binary as `cy hook`, and `CLONEYARD_SPOOL`, the clone's `spool/`. The daemon watches each running clone's spool with inotify, takes its `*.json` files in name order, records each with its session and the state it gives a running headless clone, and deletes it after the commit; a broken file, one over 16 MiB or one with another clone's session is logged and deleted. The holder of an interactive clone writes the states its terminal reports there too, as `TerminalState` files, which give the clone its state in the same order: `working`, `blocked`, and `idle` for `idle` and `done`, also over `error` and without its reason, while `clear` and any other state change nothing. At start, and when a clone's process ends, it takes what the spool holds before it cuts a turn, as a `Stop` there says that the turn ended; `clone.events` returns a clone's last events.
- `usage.tools` counts the tool calls of the node's clones since a point in time, of one project or all.
- `clone.send` starts the next turn of a clone that is `idle` or `error`: it sets the clone `working` and writes the message to the stdin of the clone's process, or, for an interactive clone, has its holder paste it into the terminal and press Enter. When the daemon runs no process for the clone, it starts `claude -p --resume <session>` on the clone's last session, in the checkout and the sandbox, with the message as its first one, or, for an interactive clone, a holder of `claude --resume <session> -- <message>`; a clone that doesn't start is `error` with the reason. A clone in a turn refuses with `Busy`, one that is `stopped` or `done` with `Ended`.
- `clone.stop` ends a clone for good, unless it is `stopped` or `done` already: it sends SIGTERM to the clone's process group, which a holder passes on to its `claude`, and SIGKILL 5 s later, which leaves the clone `stopped`, and a clone the daemon runs no process for is `stopped` at once. `clone.run`, `clone.send` and `clone.stop` take a clone one at a time, so a stop never overlaps a start. On SIGTERM the daemon does the same to every clone's process, and a clone in a turn ends `error`, with `the daemon stopped during its turn`; at start it does that to the clones still `working` or `blocked`, which a kill of the daemon leaves. A clone that was `idle` stays `idle`, without a process until its next message.
- Leftover processes: each clone process, a holder included, is recorded in `processes/<clone id>` with its pid and its start time, and the record goes when the process ends. A daemon that was killed leaves its clones running, so at start, before it reads the spools, the daemon sends SIGTERM, and SIGKILL 5 s later, to the group of each record whose pid still has that start time.
- Logs through `tracing` to stderr, and a clean shutdown on SIGTERM and SIGINT.

```toml
unsandboxed = false # true starts clones without the sandbox

[log]
level = "info" # a tracing filter; RUST_LOG overrides it
```

## Out of scope

- The protocol, which lives in `cloneyard-rpc`.
- The methods' names and types, and the OpenRPC document, which live in `cloneyard-api`.
- The database and its schema, which live in `cloneyard-store`.
- Arguments and output for people, which live in `cloneyard-cli`.
- The arguments and output of `claude`, which live in `cloneyard-provider-claude`.
- Landlock and seccomp, which live in `cloneyard-sandbox`.

[ADR 0010](../../docs/adr/0010-clone-ids-and-handles.md) explains the ids and handles of clones, [ADR 0011](../../docs/adr/0011-clone-checkout-with-git-clone-shared.md) their checkouts, [ADR 0012](../../docs/adr/0012-clone-sandbox-of-landlock-and-seccomp.md) their sandbox, and [ADR 0013](../../docs/adr/0013-hook-events-through-a-spool.md) the spool of their hook events.
