# A clone writes to Cloneyard through its spool and reads what the daemon writes to files

A clone in the sandbox can't reach the daemon's socket, and it needs both ways: to propose a decision, and to read those that hold in its project. What it writes goes into its spool, and what it reads the daemon writes to files outside the clone's directory. The socket stays closed to it.

**Writing.** `cy decision add` and `cy decision supersede`, run with `CLONEYARD_SPOOL` set, write a file `<name>-Decision.json` into the spool of [ADR 0013](0013-hook-events-through-a-spool.md) instead of calling the API. The daemon adds it as `proposed`, whatever the file says, with the clone, its last session and the file's name, so a file read twice adds one. It holds only once the user accepts it, and `accept` and `reject` refuse to run in a clone. The daemon checks everything again, as a clone can write the file itself: the text becomes one line without control characters, of at most 500, and a repo or an old decision that the project doesn't have is left out with a warning in the log.

**Finding and running the command.** At its start the daemon links `<data dir>/bin/cy` to its own binary, and that directory comes first on the PATH of every clone. The clone's `--settings` allow `Bash(cy decision add:*)` and `Bash(cy decision supersede:*)`, as a headless clone can't be asked. They don't allow `cy decision`, so that an unsandboxed clone can't accept its own proposal.

**Reading.** The briefing of [ADR 0021](0021-a-briefing-reaches-a-clone-as-an-appended-system-prompt.md) lists the decisions of the project and of the clone's repo that hold, after the rules and before the handoff, and says when to propose one. Every decision of the project that holds, other repos' too, is in `<data dir>/briefings/decisions/<project id>/decisions.jsonl`, written at each start of a clone through a temporary file and a rename. The briefing names the file when its own list isn't complete. The sandbox shows the clone the file's directory, not the file, and the settings allow `Read(//<file>)`. A proposal is in neither, as nobody has seen it yet.

The section and the handoff share 1,000 tokens outside the briefing's budget. Each has 500 for sure and takes what the other leaves; over its share the section loses its oldest decisions and the handoff its oldest items.

A decision wins over a rule, as the later section, and both win over the handoff.

## Measured

On Claude Code 2.1.323, with Haiku unless another model is named.

With the rule `Bash(cy decision add:*)` a headless clone runs:

- a text in single or double quotes, `--repo` before or after it, and `;`, `|`, `>`, `&`, `$` or backticks inside the quotes;
- the command after `cd src &&`, with `2>&1` or with `| cat`.

It is denied `cy decision accept`, `cy clone stop`, `cy` by its full path, and the command joined with `rm`, with `$(…)`, with `> note.txt` or behind a variable. Without the rule every form tried was denied.

The directory put first on the PATH of `claude` was first in its `Bash` in 5 of 5, with zsh, with bash and with shell files that set PATH anew.

A program under Landlock can't read a file it was shown once a rename has put another in its place: the rule stays on the old inode. With the directory shown it reads the new file, and still can't write there.

| | Without | With |
| --- | --- | --- |
| Keeps to a decision that the code goes against | 0 of 4 | 4 of 4 |
| Proposes what its user settled, with the briefing's instruction | 0 of 8 | 38 of 41 |
| Proposes something nobody settled | 0 of 16 | 0 of 35 |
| Names the decision that a new one replaces, with `supersede` | 0 of 6 | 6 of 6 |

- Five of the 41 and seven of the 35 ran on Opus 5.5, all as they should.
- "Record a new decision with `cy decision add`" alone got 4 of 8 proposed. Some calls were joined with `which cy` and denied, so the text says "as a command by itself".
- A decision against an earlier rule won in 4 of 4, and the clone named both sides.
- "Read it before you change code or say how this project does something, unless this list covers it" had the file read in 12 of 12 when it was needed; "Look there before you settle something that isn't listed here" in 4 of 12.
- What the sentence calls the rest matters for a question about another repo, asked 6 times each. With "those about other repos" the file was read in 1, with "2 older ones and those about other repos" in 2, and with "the decisions about this project's other repos" in 6, alone or after "2 older ones and".

## Considered options

- **The daemon's socket in the sandbox**: a clone could call every method, accept its own proposals and start clones.
- **A socket of its own with a few methods**: seccomp refuses a clone every Unix stream socket ([ADR 0012](0012-clone-sandbox-of-landlock-and-seccomp.md)), and a spool also works while the daemon is down.
- **An MCP server**: a process and its tools in the context of every clone, for two commands.
- **`cy` allowed whole, or `Bash(cy decision:*)`**: an unsandboxed clone could accept what it proposed.
- **A decision that holds at once**: text from a file or a page that a clone read would reach every later clone unseen.
- **`add` alone in a clone**: a changed decision became a second one that contradicts the first in 6 of 6.
- **The link in the clone's directory**: the clone can write there, and the daemon would write through whatever it left.
- **All decisions in the briefing**: every request of every clone would pay for them.
- **The file written at each `accept`**: the start of a clone is when the daemon writes its other files too, and the briefing is as old.

## Consequences

- A clone gets no number back, as its command ends before the daemon reads the spool.
- Nothing limits how many decisions a clone proposes.
- The section takes about 100 tokens in every clone, also in a project without decisions.
- A running clone reads a newer file once another clone of its project has started. Its briefing stays that of its session's first start until a compaction.
- An unsandboxed clone can write the file; the next start writes it again.
- Two nodes can give one project the same `D-4`, as with handles ([ADR 0010](0010-clone-ids-and-handles.md)), which sync has to settle.
- The `decision_rule` test of `tools/spike` fails once the rules allow more or less, or the directory is no longer first on the PATH.
