# A briefing reaches a clone as an appended system prompt, from a file outside its directory

What a clone starts with, its briefing, reaches Claude Code as an appended system prompt, never through the checkout. At every start of a clone, new or resumed, headless or interactive, the daemon compiles the rules of the profile, the clone's project and its repo, writes them to `<data dir>/briefings/<clone id>.md` and starts `claude` with `--append-system-prompt-file <path>`. The flag is always passed, with an empty file when there are no rules, and a file that can't be written fails the start with `cannot write its briefing: …`. The directory has mode 0700 and the file 0600; the sandbox adds the file to its `visible` paths, so a clone reads its own briefing and nothing else in the data dir, and can't write it.

A resumed clone keeps the briefing of its session's first start until the session is compacted, as Claude Code snapshots the system prompt by default; no `--system-prompt-snapshot` is passed. The daemon still writes the current rules at every start, since a compaction records the prompt of the process that runs it. So an edit of the rules reaches every clone started afterwards, and a clone that already has a session only after a compaction.

Measured on Claude Code 2.1.323:

- `--resume` keeps the appended system prompt of the session's first start, with another file and with no flag, until `/compact`; the compaction records the prompt of the process that runs it, and later resumes keep that one.
- A resume with `--system-prompt-snapshot off` takes the new file, but the next launch without it is back on the old prompt. A session started with `off` takes the file of each launch.
- Interactive `claude`, in a PTY under Landlock and seccomp, takes the flag with a file it can read and not write, for a new session and for `--resume`.
- A running process reads the file once: rewriting it between two turns changes nothing.
- An empty file appends nothing. A missing one ends `claude` with exit 1 and `Error: Append system prompt file not found: <path>`, before any model call.
- On a two-turn session, a resume on the recorded prompt read 5,340 tokens from the prompt cache and wrote 447; a resume with the snapshot `off` and a changed file read 658 and wrote 5,135.
- `--append-system-prompt-file` is not in `--help`; `--append-system-prompt` and `--system-prompt-snapshot` are.
- `/compact` works as a message of a `stream-json` session.

## Considered options

- **`--system-prompt-snapshot off` at every start**: each resume would get the current rules, but the prompt is rendered anew at every request, and after an edit the whole conversation is written to the prompt cache again.
- **`off` only at the resume after an edit**: the next launch without it is back on the old record.
- **`--append-system-prompt <text>`**: the text would be in `ps` and in the holder's command line, and the clone couldn't read its briefing again.
- **A generated `CLAUDE.local.md` or an entry in `.git/info/exclude`**: it changes what `git status`, a scan and the clone's own `git add -A` see, and the repo may have that file already.
- **A `SessionStart` hook's added context**: it arrives as part of the conversation, not of the system prompt, and again at every resume.
- **The clone's own directory**: the clone can write all of it, and Landlock can't take back part of a granted tree.
- **The runtime dir**: a logout clears it under an interactive clone whose holder outlives it.
- **The flag only when there are rules**: two paths through both modes, and a compaction wouldn't pick up rules added after the first start.
- **Cutting layers over the budget of 2,000 tokens**: the rules are the owner's own text, and whole layers would go from the end, the repo's, the most specific. Over the budget `cy rules edit`, `cy rules show` and the daemon's log warn instead.

## Consequences

- An edit of the rules reaches a clone that already has a session only after a compaction, and nothing shows which rules a running clone has. A clone started before any rules existed has none until then.
- An unsandboxed clone can write its briefing file; the next start writes it again.
- A briefing far over the budget is still passed whole.
- Each clone has one file, written again at each start and never removed, as nothing removes a clone yet.
- The `append_prompt` test of `tools/spike` fails once a resume takes the new file or drops the first start's prompt, or interactive `claude` stops taking the flag.
