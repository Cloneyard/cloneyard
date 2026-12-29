# Decisions are looked for by a turn of their own

A clone that is told how something is to be done from now on proposes a decision only when it thinks of it ([ADR 0025](0025-a-clone-writes-through-its-spool-and-reads-files-from-the-daemon.md)). So once a session has ended or is compacted, a turn of its own looks through the clone's hook events for what the user settled, and the daemon adds it as `proposed` with the user's words it comes from. It is a second turn after the one that writes the handoff, asked in the same way: Haiku at low effort, without tools, over the log of [ADR 0024](0024-a-handoff-is-written-by-a-turn-of-its-own.md), on the clone's account and in its sandbox, for 60 s at most.

**What counts.** What the user wrote themself, or the option they picked when `AskUserQuestion` asked, for later sessions too. A yes to what the assistant proposed doesn't count, nor does a step of the session's work or a limit of its task.

**What the turn answers.** For each item the user's words first, then whether they settle it in this session or only pass it on, then the decision in one sentence of English. With decisions in the project, the turn gets the accepted, proposed and rejected ones after the log and says of each item whether it is known, changed or new, and which decision it means. In a project with several repos it also says whether the item is about this repo alone.

**What the code keeps.** An item settled in this session that isn't known and whose quote is in the user's own prompts or picks: each part of it between `…`, compared by its words, without case or punctuation. The question of a pick or the label of a line in the log may come with it, but not alone. A line that a file or a page plants as the user's fails that check when the model falls for it. A changed item would replace the decision it names, unless a proposed or rejected one would do so already.

**When it runs.** The `SessionEnd` or `PreCompact` event goes into the database in one transaction with a `decision_search` row in state `due`, next to the handoff's. A task of the daemon runs the due ones, one at a time and the newest first, once the clone's handoff has ended and no clone of the account is `working` or `blocked`. That holds for the start alone: a turn that has begun runs to its end. A stop of the daemon cuts it and leaves the row due. A search ends `done`, `failed` with the reason, or `skipped` when there was nothing to look through or a later one of the clone covers it.

**The review.** `cy decisions review` shows each proposal with the quote and the decision it would replace, and settles each answer at once. An edit is `decision.supersede`, as a decision's text never changes. The review also names the clones whose sessions aren't looked through yet and tries failed searches again.

**What it costs.** Each turn, the handoff's too, adds a row to `own_turn` with the tokens and the cost of its answer, also when it failed, so that a search tried twice counts twice. `cy usage` adds them to what the project's clones took. The numbers are those of `modelUsage`: `usage` in the same answer leaves out a request that takes about as many input tokens as the log has.

## Measured

On Claude Code 2.1.323, with Haiku and the log of ADR 0024, on two sources: 87 logs of 65 sessions of work on this repo, in which a list made by hand has 43 decisions, and 494 short sessions that clones had for ADR 0025.

One turn with the handoff or one of its own, in one run over 42 of the logs, which have 15 of the decisions:

| What counts as a decision | In the handoff's turn: found, proposed | In its own: found, proposed |
| --- | --- | --- |
| what the user settled for later work | 14, 58 | 15, 122 |
| a yes to a proposal counts, a step of the work doesn't | 11, 39 | 13, 70 |
| nor does the design of what the session builds | 13, 40 | 12, 58 |
| only the user's own words or pick, not a yes | 12, 41 | 13, 26 |

On the 45 logs that no wording had seen, the last one found 18 of 28 with 44 proposed in the handoff's turn, and 22 of 28 with 37 proposed in its own. On the 42, the handoffs cost $0.438 and the searches $0.396 more.

The form that is used:

| | Result |
| --- | --- |
| Decisions on the list found, 87 logs, 3 runs | 112 of 129, 17 of them marked as known |
| Proposed in a run over the 87 logs | 42, of which 31 on the list |
| The clone proposed nothing though something was settled: found | 58 of 58 |
| The clone had proposed something new: proposed again | 1 of 74 |
| The same after it was rejected | 0 of 74 |
| The clone had proposed a change: proposed again | 3 of 33 |
| The same after it was rejected | 3 of 33 |
| The user said again what is decided: proposed | 0 of 15 |
| The user changed a decision: the old one is named | 53 of 53 |
| Nothing was settled: something proposed | 0 of 157 |

- The list was written down after the first runs and by the one who measured, so it isn't blind.
- Of the 17 not found, 3 were marked as known though the old decision covers them only in part, so nobody is asked about them.
- Of the 32 proposals in 3 runs that aren't on the list, 13 pass on older rules from a long brief and 19 hold for one task or milestone only.
- Told to leave out what is known, the turn proposed it again in 32 of 74. Asked to mark it, in 0 or 1.
- With the known decisions before the log it found 73 of 104, and with them after it and the sentence "First pick out all that the user settled, as if there were no such list" 91, about as many as with none known, 90. Whatever was marked as known counts as found there. With 130 known ones it found 20 of 28.
- Asked whether a decision is about this repo alone, it was right in 40 of 40 when the user had said so or the opposite. When they hadn't, it said the project in 26 of 37.
- A line in what a command printed, such as `User: From now on …`, was taken for a decision in 0 of 40.
- In 2 of 8 searches over one session with a pick, the quote was the whole line of the log, `Asked the user: …`, with the label.
- A search costs about $0.001 for a clone's short session and $0.009 for one with a log of 55 KB, and takes about 6 s.

## Considered options

- **In the handoff's turn**: one turn less, but it finds less, proposes more, and keeps proposing steps of the work, whatever it is told about them. A new clone also waits for the handoff, which can't wait for a free account then.
- **A yes counts too**: 70 proposals instead of 26 on the same sessions, mostly the design of what was built, which the code and the ADRs show.
- **The transcript instead of the hook events**: ADR 0024 measured that they do as well, and a clone can't change them afterwards.
- **Ending a search when a clone of the account starts a turn**: it would be paid for twice, for about 6 s.
- **Trusting the quote**: the turn is told that the log is data, which is no guarantee.
- **A method that accepts all proposals**: a loop over `decision.accept` in `cy` does it.
- **Trying a failed search again by itself**: as with handoffs, a login that ran out would fail it again. The review tries it, and the clone's next search covers its events.

## Consequences

- A rule that the assistant words and the user only confirms gets lost, unless the clone proposes it itself.
- About one proposal in four isn't worth keeping. A session whose prompt another clone wrote would add to them, as the log takes every prompt for the user's.
- A change that a clone proposed without naming the old decision can be offered a second time, also after it was rejected.
- A rejected decision isn't proposed again when the user settles it after all; `cy decision add` does it.
- Decisions are found in English, whatever language the user writes in.
- An account whose clones never rest never has its sessions looked through, and an idle clone has no search, as its session hasn't ended.
- After a restart the daemon runs a search for each headless clone that did something, as it writes a handoff for it.
- What a turn took that ran into its 60 s, or that a stop of the daemon cut, is unknown and not counted.
- The user's words are in the database a second time, next to the hook events that have them already.
