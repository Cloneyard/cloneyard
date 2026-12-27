# A headless clone keeps its process between turns and starts again at its next message

A headless clone lives for more than one turn. After a `result` its `claude -p` stays, with its stdin open, and the clone is `idle`, or `error` with the reason when the result has `is_error`; `clone.send` writes the next message to that stdin. So `error` says that the last turn failed or was cut, not that the clone is over. A clone that is `idle` or `error` takes a message, one that is `working` or `blocked` refuses it, as nothing queues messages, and only `stopped` and `done` are for good. No headless clone ends `done` any more. The daemon keeps no line of `claude`'s stdout or stderr over 16 MiB: it logs the line once and reads on after its end, so a clone can't fill the daemon's memory.

The process is not the clone. When a clone gets a message and the daemon runs no process for it, because the daemon restarted or `claude` ended, the daemon starts `claude -p --resume <session>` on the clone's last session, in the checkout and the sandbox, with a new telemetry token and the message as its first line. Nothing starts when the daemon does. On SIGTERM the daemon ends the processes as before: a clone in a turn becomes `error` with `the daemon stopped during its turn`, and an idle one stays `idle`.

A killed daemon leaves its clones running. So each process is recorded as `processes/<clone id>` in the runtime dir, with its pid and its start time, and the next daemon first sends SIGTERM, and SIGKILL 5 s later, to the group of each record whose pid still has that start time. Then it takes what the spools hold, and only then cuts the turns that are still open, as a `Stop` in a spool says that a turn ended while the daemon was down. The process of a clone ends the same way: the spool first, then the cut.

Measured on Claude Code 2.1.323:

- `--resume` keeps the session id and the context, and refuses `--session-id` next to it.
- A resumed process prints no `system/init` until its first message, which can be written right after the start.
- After a `result` with `is_error` the process answers the next message, and the failed turn fires no `Stop` hook.
- SIGTERM to the group in the middle of a tool ends `claude` in under a second, and the session resumes afterwards.
- A session whose first message never reached its transcript can't be resumed: `No conversation found with session ID`.
- A `claude` whose daemon was killed works on until its turn ends, 28 s in the test, and a second process may resume a session that still runs.
- An idle headless `claude` holds 213 MB.
- The lines the daemon needs are short, 5 KB for `system/init` and up to 4 KB for a `result`; the line of a tool result, which it ignores, had 1.4 MB for an image, 13 MB for an edit of a 12 MB file and 39 MB for a 15 MB PDF.

## Considered options

- **Starting every clone again when the daemon starts**: each idle clone would hold its 213 MB from the start, though it may never get a message, and a `claude` that ended while the daemon ran would need the start at the next message anyway.
- **A process for each turn**: every message would pay the start of `claude` and of its MCP servers, and what a turn left running in the background would end with it.
- **Letting a leftover process finish its turn**: its telemetry token died with the daemon, nobody reads its `result`, and nothing keeps a message from starting a second process on its session.
- **`PR_SET_PDEATHSIG`**: it follows the thread that started the process, not the daemon, and reaches `claude` alone, not the tools it started.
- **A systemd scope per clone**: it comes with the holders of interactive clones, and the pipes of a headless clone would still die with the daemon.
- **The record in the database or in the clone's directory**: a pid is no entity for the change log of [ADR 0008](0008-entity-change-log.md) and is stale after a reboot, which clears the runtime dir, and a clone could write any pid into its own directory.
- **Starting a session without a transcript anew**: it takes a daemon that died within the first second of a clone, so that clone stays `error` with Claude Code's reason.

## Consequences

- An idle clone holds its process for as long as the daemon runs; only `cy clone stop` ends it.
- `clone.run`, `clone.send` and `clone.stop` take a clone one at a time, so a stop never overlaps a start.
- A message written to a process that is just ending is lost, and the clone becomes `error` with how the process ended.
- A clone starts again sandboxed or not as its own record says, whatever `node.toml` says by then.
- A leftover process whose `claude` has ended leaves its tools running, like any `claude` that ends by itself.
- A logout clears the runtime dir, so a process that outlives it has no record.
- A hook never changes `error`, so a `Stop` that arrives after a failed `result` leaves the reason in place; the `done` in the consequences of [ADR 0013](0013-hook-events-through-a-spool.md) is now `idle`.
- A clone's telemetry token still lives only as long as its process, as in [ADR 0014](0014-telemetry-through-a-local-otlp-receiver.md): each start gets a new one.
- The `resume` test of `tools/spike` fails once `--resume` changes the session id, a resumed process no longer waits for its message, or a failed turn ends the process.
