# cloneyard-cli

The `cloneyard` binary and its short alias `cy`: a thin client of the daemon, and the command that runs it.

## Commands

- `cy account add <name>` runs `claude auth login` with `accounts/<name>/claude` in the data dir as its config directory, marks Claude Code's first-run screens as seen there and adds the account; a cancelled or failed login removes the directory. `cy accounts` lists the accounts with their providers and directories.
- `cy clone run --project <p> --account <a> "<prompt>"` starts a headless clone and prints its handle, and fails with the reason when the clone did not start; with `--interactive` it starts Claude Code's own terminal interface instead, in a holder, and the prompt is optional. `cy clone send <handle> "<message>"` sends a clone that is `idle` or `error` its next message, which an interactive one gets as a paste and Enter, and prints `working` and the handle; it fails with the reason when the clone could not start again, and with the clone's state when it is in a turn or has ended. `cy clones` lists the clones with their projects, accounts, modes and states, and marks those without the sandbox `unsandboxed`, `cy clone show <handle>` shows one with its reason, sandbox, branch, checkout, sessions and last 10 hook events, each with its tool and age, and `cy clone stop <handle>` ends one for good, with its processes when it has any, unless it is stopped or done already.
- `cy daemon` runs the daemon in the foreground until SIGTERM or Ctrl+C.
- `cy ping` prints the daemon's version, the node id and the round-trip time of one call.
- `cy project add <path> [--name <name>]` adds the git repo at the path as a project and prints its name and id; `cy projects` lists the projects with the paths of their repos.
- `cy usage tools` lists the tool calls of the clones since `--since`, 7 days by default, of one `--project` or all: per tool and the start of a command or a path, the calls, the average result in tokens, the errors, the retries after an error and the denials.
- `cy hook <event>`, hidden from `--help`, writes the JSON on stdin into the spool that `CLONEYARD_SPOOL` names; Claude Code runs it for each hook of a clone. It prints nothing on stdout and always exits 0, with the reason of a failure on stderr.
- `cy holder --socket <path> --spool <dir> --cols <n> --rows <n> -- <program>`, hidden from `--help`, holds the program on a PTY of that size and serves it on the socket, as `cloneyard-holder` describes, and writes each state the program reports into the spool as `<time>-<pid>-TerminalState.json`. It prints `ready` once the socket listens, passes SIGTERM on to the program's process group and exits with the program's code; the daemon starts every interactive clone through it.
- `cy sandbox <policy> -- <program>`, hidden from `--help`, enters a clone's sandbox and runs the program in it; the daemon starts every clone through it.
- `cy rpc schema` prints the OpenRPC document that the daemon serves, in the format of `schema/cloneyard.openrpc.json`.

## Out of scope

- Logic behind the commands: each one calls the daemon's API and prints the answer, or the method's own error with exit code 1. The exceptions are `cy hook`, which runs inside a clone's sandbox, away from the daemon's socket, `cy holder`, which the daemon starts for each interactive clone, and the Claude Code login of `cy account add`, which needs your terminal, as [ADR 0009](../../docs/adr/0009-account-login-in-the-cli.md) explains.
