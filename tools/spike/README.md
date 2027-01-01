# Claude Code contract test

`cloneyard-spike.py` checks that Claude Code still does what Cloneyard relies on: the flags and subcommands it calls, headless sessions in stream-json, which resume under the same id after a cut or a failed turn and keep a repo's `allow` list only in a folder trusted by the key, the rule that lets a clone run `cy decision add` from the directory first on its `PATH` but not `cy decision accept`, hooks through `--plugin-dir` and `--settings`, which a checkout's `disableAllHooks` must not turn off, the attribution that `--settings` turn off, read from the requests to a fake API on localhost, OpenTelemetry to a local receiver, also with the exporter variables and token of a clone, with the tool call ids of the hooks and across a gap of the receiver, `--json-schema`, the turn that writes a handoff, which leaves no transcript and runs nothing that the account's settings name, the OSC 7501 terminal states, an interactive session as a clone runs it in a PTY under Landlock and seccomp (the trust key, a prompt argument, no state at a start-up dialog, a whole repaint after a size change, the terminal modes, a rejected permission, SIGTERM, a closed terminal and `--resume`), an appended system prompt, which `--resume` keeps from a session's first start until a compaction, headless and interactive, background sessions, whose session still leaves the Landlock of the client that started it, the first-run screens of a new config directory, Landlock and the seccomp filter of a clone, and the native sandbox outside and inside them. `--list` names every test and what it checks.

Run it after every Claude Code update, and on a new machine before Cloneyard runs there. It isn't part of CI, because it needs a logged-in account.

## Requirements

Linux, Python 3.9 or later and Claude Code; the script uses only the standard library. The sandbox tests also need `bubblewrap` and `socat`.

## An account directory of its own

Give the script its own `CLAUDE_CONFIG_DIR` with `--config-dir`: when it shares `~/.claude` with your open sessions, the OAuth token refresh fails. `bg_escape` runs only with it, since it starts the account's supervisor of background sessions, and only with the report folder outside `/tmp`, which its sandbox can write. Log that directory in once:

```bash
mkdir -p ~/.local/share/cloneyard/accounts/spike/claude
CLAUDE_CONFIG_DIR=~/.local/share/cloneyard/accounts/spike/claude claude auth login
```

On a machine without a browser, run `claude setup-token` on another one and export the token as `CLAUDE_CODE_OAUTH_TOKEN` before the run.

## Running it

```bash
tools/spike/cloneyard-spike.py --config-dir ~/.local/share/cloneyard/accounts/spike/claude
```

The default set makes a few small calls to Haiku on your plan; `--model` picks another model.

- `--offline` skips every test that calls the model.
- `--only` and `--skip` take test ids, comma-separated.
- `--with-rc` adds Remote Control, which registers a session in your account.
- `--accounts DIR_A,DIR_B` adds two accounts working in parallel.

`--help` lists the rest.

## The report

Each run writes `report.md`, `report.json` and the raw output of every test to `cloneyard-spike-<timestamp>/` in the current directory, or to the folder `--out` names. The script exits with 1 when a test FAILs; a WARN doesn't fail the run.

The report masks e-mail addresses, tokens and the account's organization and ids, but it keeps the prompts, paths and transcripts of the test sessions, so read it before you paste it anywhere. At the end the script removes what Claude Code stored about its scratch repos; `--keep-cc-data` keeps it.

A FAIL means that Claude Code no longer does what Cloneyard expects, or that the test misreads it: open an issue with that test's section of `report.md` and the Claude Code version.
