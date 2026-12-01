# Holders outlive the daemon in systemd scopes, and the next daemon adopts them

A holder of [ADR 0017](0017-interactive-clones-run-in-a-holder.md) no longer ends with the daemon. The daemon starts it as `systemd-run --user --scope --quiet --collect --unit=cloneyard-<handle>-<ulid> -- /proc/<daemon pid>/exe holder …`, in a scope of its own outside the daemon's cgroup, with a new unit name for each start. Whether `systemd-run --user --scope` works is checked once, at the first interactive start, and without a user manager the holder starts directly. Either way `cy holder` calls `setsid` first, so it leaves the daemon's session and process group, and the daemon starts it without a process group, with stdin and stdout on `/dev/null` and stderr in `holders/<handle>.log`, and waits up to 10 s for its socket to greet it.

Every stop of the daemon leaves the holders running, a SIGTERM as much as a kill, since a restart is a stop and a start. Headless clones keep [ADR 0016](0016-headless-clones-resume-at-their-next-message.md); only `cy clone stop` or the end of `claude` ends an interactive clone. The daemon watches a holder through a pidfd rather than as its child, so it watches an adopted one the same way. When a holder ends, the daemon takes the spool and then reads `holders/<handle>.exit`, which the holder writes with its program's exit code, through a temporary file, before it removes its socket: 0 leaves the clone `done`, and any other code, or no file, cuts its turn with the reason and the last line of the log.

At its start the daemon greets the holder on each socket in `holders/`. One whose `hello` gives a protocol in the range the daemon speaks, `1..=1` today, for an interactive clone that hasn't ended, is adopted: its pid from the socket's peer credentials, a pidfd, its process record, its spool watched and the telemetry token of its clone valid again, which the daemon kept in `holders/<handle>.token`, mode 0600. A holder of another protocol is ended with a warning that names its version, and its clone starts again on its session at its next message or attach. A socket nobody listens on is removed. Then the daemon ends every other recorded process, takes the spools, reads the exit files of the holders that ended meanwhile, cuts the open turns of all but the adopted clones and removes the files of the holders that are gone. `holders/` joins the paths a clone can't read.

`cy attach` keeps a second connection to the daemon for its whole run. When its stream ends and that connection still answers a ping, the clone has ended; otherwise it prints `the daemon is gone; waiting for it, Ctrl+] detaches`, tries `clone.attach` every 250 ms, and once it gets an answer clears the screen and goes on, or prints that the clone ended. The API doesn't change.

Measured on systemd 255, kernel 7.0 and Claude Code 2.1.323:

- `systemd-run --user --scope` runs the program in its own process: its pid, environment and directory stay, its exit code passes through, it sits in `app.slice/<unit>.scope`, and it takes 10 ms.
- A scope stays when the unit that started it stops, and goes once its last process has ended; `systemctl --user stop` on it ends its processes.
- Under `systemd-run`, `/proc/self/exe` is `systemd-run` itself, while `/proc/<caller pid>/exe` is the caller's binary, also once a rebuild replaced it on disk.
- A unit name that is still loaded is refused. Without a user manager `systemd-run` fails with exit code 1, also in an environment that sets `XDG_RUNTIME_DIR` elsewhere and drops `DBUS_SESSION_BUS_ADDRESS`.
- `Command::setsid` is unstable on Rust 1.100, while `rustix::process::setsid` and `pidfd_open` are safe. tokio 1.54 registers a descriptor with its reactor only through an `unsafe` call or a deprecated one, which the spool's inotify already uses.
- With its receiver gone for 11 s and back on the same port, a Claude Code session goes on, the next turn's `api_request` arrives, and the records of the turn in the gap never do.
- A holder of a `cy` that was rebuilt between the stop and the start is adopted by the new one, and an open `cy attach` gets the screen back with Claude Code's modes and a repaint.

## Considered options

- **The scope through D-Bus**: `zbus` would be a large dependency for one call, and `systemd-run --scope` keeps the holder's pid, environment and directory, so no secret lands on a command line.
- **`/proc/self/exe` or the path of the binary**: the first is `systemd-run`, and the second may hold a newer binary by then, which would start a holder the running daemon can't talk to.
- **One unit name per clone**: the scope of the last start may still be loaded, and two nodes of one user can both have a CT-0002.
- **Leaving holders running only when the daemon is killed**: a restart is a stop and a start, and an upgrade is one too.
- **Leaving a holder of an unknown protocol running**: it would be a clone that takes no message, attach or resize.
- **The exit code in the spool**: the clone writes its own spool, so it could end itself `done` with a holder still running.
- **A connection kept open, or a `wait` method, instead of a pidfd**: it would need the protocol, and the connection would cost each holder its farewell second at the end.
- **The holder's stderr on a pipe**: it breaks with the daemon, and `eprintln!` panics on a broken pipe.
- **A reattach in the daemon**: the client knows whether its terminal is still there, and attaching again while the daemon runs would start a `claude` that fails at its start over and over.

## Consequences

- An interactive clone in a turn stays `working` across a restart, and its `claude` gets no `--resume`; `claude --resume` starts only after its holder has ended.
- This replaces the paragraph of ADR 0017 that ends a holder with its daemon; the protocol keeps the version before a change in the daemon's range for a release.
- A logout ends the user manager and its scopes unless the user has lingering on, and then the clones start again as ADR 0016 says; without a user manager a holder still outlives the daemon, in its session.
- Telemetry sent while the daemon is down is lost, so the usage of such a turn stays too low. With `[telemetry] port = 0` a clone that outlives a restart sends to the old port for good.
- A clone's telemetry token outlives a restart in `holders/`, which only the user reads, and still ends with its process, as [ADR 0014](0014-telemetry-through-a-local-otlp-receiver.md) says.
- A process of a clone that outlives its `claude` keeps its scope alive; the scope has no memory or CPU limits.
- A holder whose socket file is gone is found only by its process record, and ended.
- A clone still lists the names in `holders/`, as it does in any hidden directory.
- The `receiver_gap` test of `tools/spike` fails once a session no longer survives a gap of its receiver or the next turn's telemetry no longer arrives, and warns while what the gap sent is lost.
