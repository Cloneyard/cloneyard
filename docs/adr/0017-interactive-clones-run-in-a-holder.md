# Interactive clones run in a holder of Cloneyard's own, not in `claude --bg`

An interactive clone runs Claude Code's own terminal interface in a holder: `cy holder`, which the daemon starts in a process group of its own and records in `processes/` like a headless `claude`. The holder opens a PTY of 120 by 40 and starts `/proc/self/exe sandbox <policy> -- claude --session-id <uuid> --no-chrome --settings <json> [-- <prompt>]` on it, as its controlling terminal and in a session of its own, with no descriptor but 0 to 2, in the checkout, which the daemon first marks as trusted with `projects[<checkout>].hasTrustDialogAccepted` in the account's `.claude.json`. The holder stays outside the sandbox: its socket, `holders/<handle>.sock` in the runtime dir, lies where no clone can write, and the seccomp filter of [ADR 0012](0012-clone-sandbox-of-landlock-and-seccomp.md) keeps the clone from connecting to it. No permission mode is set, so the account's own applies. `--no-chrome` keeps away the dialog that offers the Chrome extension, and the clone off the browser whose profile the sandbox hides.

The holder answers Claude Code's `OSC 7501 ; ?` probe and no other query, and writes each report Claude Code makes about itself into the clone's spool as a `TerminalState` file, in one order with the hooks of [ADR 0013](0013-hook-events-through-a-spool.md). Those reports are the source of an interactive clone's state: `working`, `blocked`, and `idle` for `idle` and `done`, over `error` too and without its reason, as a turn typed in an attached terminal never goes through `clone.send`; `clear` changes nothing. Claude Code reports nothing while a dialog waits at its start, so when no report follows its first probe within 3 s the holder writes one of its own, `blocked` with `kind=startup`, which the next report replaces. Its hooks are still recorded, for its sessions and tool calls. Exit code 0, which `/exit` gives, leaves the clone `done`; any other end keeps the rule of [ADR 0016](0016-headless-clones-resume-at-their-next-message.md).

The holder serves JSON-RPC on its socket, with the version of its protocol, 1, in `hello`: `paste`, a bracketed paste without any `ESC [ 201 ~` in it and Enter 400 ms later, which `clone.send` uses; `resize`; and `attach`, after whose response the connection carries the terminal's raw bytes. `clone.attach` bridges a client's connection to that stream through the daemon, which takes it over after its own response, and `cy attach` puts its terminal in raw mode, with Ctrl+] to detach. On attach the holder sends the private modes as Claude Code last set them, then gives the PTY the terminal's size, or a row less for 100 ms and then the size again when it is the same, since only a change of size makes Claude Code repaint. The holder keeps no screen of its own.

Until the holders outlive the daemon, a holder ends with it: SIGTERM to its group reaches `claude`, a killed daemon's holders end at the next start, and an interactive clone starts again on its last session with `claude --resume` at its next message or attach.

Measured on Claude Code 2.1.323:

- A `claude --bg` session is a child of a supervisor per account, never of the call that asked for it. With an unsandboxed supervisor running, a session that a client under Landlock starts writes outside that client's write list, and a supervisor that clone A started would put clone B's session under A's sandbox.
- Under the seccomp filter the supervisor can't listen on its socket, and a client under the filter killed a healthy supervisor with its live sessions after about 30 s.
- With the trust key and `--no-chrome`, `claude --session-id <uuid> --settings <json> -- "<prompt>"` in a PTY shows no dialog and is `working` 0.9 to 1.9 s after its start; without a prompt it reports `idle` after 0.9 s.
- The states on OSC 7501 are `idle` at the first prompt, `working`, `done` after a turn, `blocked` with `kind=permission` and `msg` in base64, `idle` after a rejected permission and `clear` at the exit, each with `app=claude-code`.
- A terminal that answers only the status probe is enough. Claude Code then leaves synchronized output off and, with no answer to `CSI ? u`, the kitty keyboard protocol too, so Ctrl+] arrives as one byte.
- A rejected permission prompt fires no `Stop`, and `Notification` with `permission_prompt` came no sooner than 3 s after the prompt, while OSC 7501 said `blocked` 70 ms after `PreToolUse`.
- A change of size makes Claude Code repaint its whole viewport: `CSI H`, `CSI 2K` on every row and every line of the frame, which a new terminal fed only those bytes shows as the old one does. SIGWINCH without a change prints only `CSI 16 t` and `CSI c`, and rows minus one and back at once print nothing, while 20 ms, 100 ms and 300 ms apart give one repaint.
- A repaint sets none of the modes Claude Code sets at its start: `?2004h`, `?1004h`, `?2031h` and the cursor's `?25`. It uses no alternate screen, so only the viewport comes back; lines that scrolled off stay with the terminal that showed them.
- SIGTERM ends it in 0.75 s with exit code 143 and `clear`, and closing the PTY master in 1.0 s with exit code 0, both with `SessionEnd`.
- `claude --resume <session>` in a PTY keeps the session id, fires `SessionStart` with `source: resume`, redraws the transcript and reports `idle`.
- While the account has no `claudeInChromeDefaultEnabled` and the Chrome extension is found, every start without `--no-chrome`, new or resumed, stops at a dialog that offers the extension, as long as a feature flag that Anthropic sets remotely is on.
- A repo's `.mcp.json` and an import in its `CLAUDE.md` of a file outside the checkout each bring a dialog too. Claude Code keeps the answer per checkout, so every clone of the repo asks.
- At a dialog Claude Code has sent the probe, 0.4 to 0.7 s after its start, but reports no state and has fired no hook, not even `SessionStart`. The first report comes 0.2 s after the answer.
- Without a dialog the first report follows the probe within 0.1 s, 0.3 s with eight starts at once, 1.3 s with four on one core, and 0.05 s for `--resume` of a 20 MB session.

## Considered options

- **`claude --bg` in the clone's sandbox**: the session is the supervisor's child, so it never gets the clone's sandbox, and under the seccomp filter the client kills the supervisor.
- **One `--bg` supervisor per account, which the daemon starts in a sandbox**: every clone of the account would share one Landlock, and the supervisor needs the Unix stream sockets that the filter denies.
- **An account directory per clone, for a supervisor per clone**: a login per clone, and the socket rule relaxed all the same.
- **`--bg` without Cloneyard's sandbox**: the clone would reach the secrets, the repos and the daemon that the sandbox hides.
- **tmux per clone**: it doesn't answer the `OSC 7501 ; ?` probe, so the clone reports no states, it is one more dependency, and its Ctrl+B prefix clashes with Claude Code.
- **A vt100 screen model in the holder**: a second copy of the screen that can drift from Claude Code's, which doesn't know `?1004` or `?2031` and brings back no more than the viewport either.
- **The hooks as the state**: a rejected permission leaves the clone `working`, and `blocked` comes seconds late.
- **Answering every terminal query in the holder**: a second set of answers next to an attached terminal's own would reach Claude Code as input.
- **The socket named by the clone's ULID**: the path passes the 108 bytes of a socket address under a deep runtime dir.
- **`portable-pty`**: it is blocking, with a thread per direction; `pty-process` with tokio makes the PTY the controlling terminal without `unsafe` in Cloneyard's crates.

- **`claudeInChromeDefaultEnabled` in the account's `.claude.json`**: keeps the dialog away as `--no-chrome` does, but changes the account's own configuration.
- **A wait counted from the start, in the daemon**: the daemon doesn't see the probe, and four starts on one core took 3.9 s to send it.
- **A state for a clone that is starting**: one more state in the API and every client, for a second of each start.
- **Approving a repo's `.mcp.json` for its clones**: its servers run code that the repo names, so it stays the owner's answer.

## Consequences

- `claude agents`, `logs` and `attach` don't see a clone's session.
- A turn in flight ends with the daemon, as a headless one does.
- A clone can forge its terminal states as it can its hook events, since it writes its own spool.
- Claude Code rewrites `.claude.json` while it runs, so a running clone of the same account can drop the trust key between its write and the start; the trust dialog then waits in the terminal, the clone is `blocked`, and `cy attach` shows it.
- A start that is silent for more than 3 s after its probe shows as `blocked` until its first report, and one at a dialog as `working` until then.
- A message pasted while a dialog is up, or while you type in an attached terminal, lands where the cursor is.
- A nudge that Claude Code coalesces repaints nothing, and the screen fills at the next output or change of size.
- What an attached clone prints reaches your terminal as it is, as with any program you run in it.
- The `interactive` and `osc7501` tests of `tools/spike` fail once Claude Code under Landlock and seccomp no longer reports its states on a terminal that answers only the probe, no longer repaints after a change of size or no longer resumes in a PTY, and `bg_escape` warns once a `--bg` session no longer leaves its client's Landlock, the point to look at `--bg` again.
