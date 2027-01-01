# cloneyard-provider-claude

Claude Code as a provider: what Cloneyard knows about starting `claude` for an account, shared by the CLI and the daemon.

## Scope

- `command`: `claude` with an account's directory as its `CLAUDE_CONFIG_DIR`, and without the `ANTHROPIC_*` and `CLAUDE*` variables, which would log it in some other way or tie it to a surrounding session.
- `foreign`: whether `command` leaves a variable out, so that settings can refuse to pass it on.
- `settings`: a clone's `--settings`, with a hook for each event in `hook::EVENTS` that runs `cy hook <event>` and `"disableAllHooks": false`, so no settings file in the checkout turns them off; inside Cloneyard's sandbox it also turns Claude Code's own sandbox off, whose `bwrap` can't start there, and it allows `cy decision add` and `cy decision supersede`, and `Read` of the files outside the checkout it is given, such as the repo's scan and the project's decisions.
- `inside_sandbox`: turns off the auto-updater through `DISABLE_AUTOUPDATER`, as it would replace the `claude` that runs outside the sandbox.
- `headless::command`: `claude -p` with stream-json in and out, the given settings and the briefing file as `--append-system-prompt-file`, on a new session with `--session-id` or on one it resumes with `--resume`, with `--permission-prompts none`, so a tool that would ask for permission is denied at once; `headless::user_message` is the line that sends it a message.
- `interactive::command`: Claude Code's own terminal interface for an interactive clone, on a new session with `--session-id` or on one it resumes with `--resume`, with the given settings, the briefing file as `--append-system-prompt-file` and, when there is one, the first message after `--`; with `TERM=xterm-256color` and `COLORTERM=truecolor`, without the variables that name another terminal, such as `TMUX` or `TERM_PROGRAM`, and in the account's own permission mode, so a tool asks for permission where the account says so.
- `config::skip_onboarding` marks the first-run screens as seen in an account's `.claude.json`, and `config::trust` marks a folder as trusted there, so `claude` starts in a checkout without its trust dialog; both read the file, which has to be a regular one of at most 16 MiB and no link, change it and put it back in one rename through a new temporary file, one at a time in a process.
- `login::identity`: the Claude account and organization of a directory's login, from `oauthAccount` in its `.claude.json`, which stays after the login has run out; `login::give` puts the `.credentials.json` of one directory in place of another's, in one rename.
- `headless::parse`: the events on its stdout that a clone's state needs, `system/init` with the session id, `assistant` with the error `authentication_failed`, which says that the login failed, and `result`, which is an error whenever `is_error` is true, whatever its `subtype` says, with its reason from `terminal_reason` and the `result` text or, without one, the first of `errors`.
- `hook::parse`: what a hook's JSON tells, its session, its tool, the id of its tool call with the command of `Bash` or the path of a file tool, and the state it gives a clone (`Notification` with `permission_prompt` gives blocked, `Stop` idle, a prompt or a tool hook working), whether the session hands off with it, and the JSON without `tool_response`, which can hold a whole file, but for what a `Bash` call printed, up to 1,000 characters each of stdout and stderr.
- `digest::digest`: the log of a session for the turn that writes its handoff, from its hooks and the JSON that `hook::parse` gave of each: what the user wrote, each tool call with its error or what a command printed, what each subagent reported and the last message of each turn, in at most 200,000 bytes.
- `quote::Said`: what the user wrote in a session or picked when the assistant asked, from the same hooks and JSON as `digest::digest`, and whether a quote is in it, word for word but whatever its case and punctuation.
- `answer::command`: a `claude -p` that answers its stdin once, in JSON of a given schema, with Haiku at low effort, without tools or a session, and takes nothing from the account's directory but the login; `answer::parse` gives the JSON, or why there is none, and what the turn used.

## Out of scope

- Running and supervising the process, which the CLI does for a login and the daemon for a clone.
- Other providers, each of which gets a crate of its own.
