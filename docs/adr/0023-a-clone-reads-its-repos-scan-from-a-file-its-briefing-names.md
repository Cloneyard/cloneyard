# A clone reads its repo's scan from a file its briefing names

A clone gets its repo's last scan as a file it can read, not as part of its system prompt. At every start of a clone, new or resumed, the daemon writes the scan, as `cy repo scan` prints it, to `<data dir>/briefings/scans/<repo id>.txt`, and the briefing names the file in a short section between the commands and the rules: `Cloneyard scanned repo <name> at commit <short> on <day>. Read <path> for its stack, commands, CI, lines of code, licence, history, docs and agent files.` The directory has mode 0700 and the file 0600, written through a temporary file of the clone's own and a rename, as two clones of one repo may start at once. The sandbox adds the file to its `visible` paths, and the clone's `--settings` allow `Read(//<path>)`, as Claude Code asks before it reads a file outside the working directory, and a headless clone can't be asked. A repo without a scan, or whose last scan read no commit, gets neither the file nor the section, and its clones start as before.

The scan of this repo is about 1,500 tokens, three quarters of the briefing's budget of 2,000, and a clone needs it now and then, when it looks for a command or the shape of the code; the section costs about 60.

Measured on Claude Code 2.1.323: a headless clone's `Read` of the file was denied as needing an approval, and it answered from the briefing alone; with `Read(//<path>)` in `--settings` it read the file without asking.

## Considered options

- **The scan inside the briefing**: every clone would pay for it in every request, and the rules would be left a quarter of the budget.
- **A command that gives a clone the scan**: a clone can't reach the daemon's socket.
- **A file in the checkout**: it changes what `git status` sees, as [ADR 0021](0021-a-briefing-reaches-a-clone-as-an-appended-system-prompt.md) says of the briefing.
- **A file per clone**: `rules.show` couldn't name the path a clone gets, and every clone of a repo would hold the same text.
- **`--add-dir` with `briefings/scans/`**: it makes the directory a working directory of the clone, with more than reading it, for one file.
- **The scan's JSON**: it is longer than the text, which already cuts each list at its cap and reads like what a person sees.
- **The section after the rules**: the rules say the later section wins, and they should win over anything Cloneyard adds.

## Consequences

- The file is as old as the repo's last scan: nothing scans again after the add, so a new commit reaches clones only after `cy repo scan`, at the next start of a clone of the repo.
- A running clone may read a newer scan than the one its briefing names, once another clone of its repo has started.
- An unsandboxed clone can write the file; the next start writes it again.
- The file is never removed, as a briefing isn't.
- The sandbox's `visible` paths must exist, so the file is listed only once written: a write that fails fails the start with `cannot write its briefing: …`.
