# A handoff is written by a turn of its own over the session's hook events

When a clone's session ends or is about to be compacted, a turn of its own writes the handoff: Haiku at low effort, without tools, over the session's hook events, on the clone's account and in its sandbox. The clone isn't asked for anything, as nobody is there to ask after `/exit`, a closed terminal, a stop of the daemon or a cut turn. The `SessionEnd` or `PreCompact` event goes into the database in one transaction with a `handoff` row in state `due`, so a stop of the daemon loses none. A task of the daemon writes the due ones, one at a time and the newest first, and a turn that a stop of the daemon cut runs again after the next start. A handoff ends `written`, `failed` with the reason, or `skipped` when there was nothing to write or a later one of the clone covers it.

The turn reads a log that the daemon makes from the clone's hook events since its last written handoff: what the user wrote, each tool call with its input cut short, the error of a failed one and what a command printed, what each subagent reported, and the last message of each turn. The log has at most 200,000 bytes and leaves out its oldest steps when there are more. For it, the event of a `Bash` call keeps 1,000 characters each of the command's stdout and stderr. The answer is JSON of a given schema with four lists: what is done, in progress and next, and the open questions.

What an earlier handoff left open goes on word for word. The turn gets the open items of the clone's own last handoff, or else of the one it started from, each with an id, and names the ids that the session settled or that its own lists say again. The daemon takes those off and puts the others into the new handoff, each with the clone that left it. What another clone had done doesn't go on, so a step for another repo says itself what it needs from this one, such as the name of a field and its format.

A clone can write its account's directory, so nothing in it but the login may act on the turn. `claude` gets `--tools "" --safe-mode --setting-sources "" --strict-mcp-config --no-session-persistence`, runs in `turns` in the data dir and not in the clone's directory, which may be gone by then ([ADR 0027](0027-a-removed-clone-keeps-its-row-and-loses-its-files.md)), without the spool and the telemetry token, for 60 s at most, and leaves neither a session nor a transcript.

A new clone starts from the last written handoff in its repo, whichever clone left it, or from the last one of the clone that `clone.run` names in `from`, in any repo of the project. The run waits up to 60 s for one that is due, as a stop and the next run often follow each other. The clone keeps that handoff for good: each of its starts writes the same one at the end of its briefing ([ADR 0021](0021-a-briefing-reaches-a-clone-as-an-appended-system-prompt.md)), after the rules. The section says that it is background and no task, that the rules win, and which branch the work is on. From another repo, whose code is never in the clone's checkout, it names both repos instead of the branch, and has the clone build on the names and formats given and do its own repo's part. It says the same of an item that a clone in another repo left, which ends with that repo: `(CT-0001 in api)`. It takes at most 1,000 tokens outside the briefing's budget, which it shares with the decisions of [ADR 0025](0025-a-clone-writes-through-its-spool-and-reads-files-from-the-daemon.md), and a longer one loses its oldest items, first those that are done.

Measured on Claude Code 2.1.323, on two kinds of sessions that Haiku ran three times each: one that ended after three of its four steps, where a handoff has to hold 7 facts, and one cut in the middle of a command, where it has to hold 5.

| What writes the handoff | Facts, ended | Facts, cut | Cost | Seconds |
| --- | --- | --- | --- | --- |
| a turn over the hook events, with 1,000 characters of each output | 147 of 147 | 104 of 105 | $0.0006–0.0022 | 4–10 |
| such a turn without any output | 63 of 63 | 45 of 45 | $0.0007–0.0016 | 7–11 |
| such a turn over a digest of the transcript | 63 of 63 | 42 of 45 | $0.0009–0.0023 | 4–9 |
| Haiku with `Read`, on the transcript | 19 of 21 | 14 of 15 | $0.04–0.80 | 37–143 |
| a fork of the session, its prompt cache still warm | 21 of 21 | 15 of 15 | $0.009–0.016, on Opus $0.24 | 4–8 |
| the clone, in a last message | 13 of 14 | can't be asked | $0.0015–0.0022, on Opus $0.037 | 4–9 |
| the clone, in a file its briefing asks it to keep | 14 of 14 | 0 of 10 | in its own turns | – |

- Without any output, a handoff of the cut session called 3.2 results unknown on average that the clone had seen, and with 1,000 characters 0.8. With 300 or 2,000 it was 1.1.
- `SessionEnd` fires after `/exit`, `/clear`, a closed terminal and SIGTERM, also in the middle of a turn, and not after SIGKILL. A denied call and a cut one look the same: a `PreToolUse` and nothing after it.
- With `--safe-mode` alone, an `apiKeyHelper` in the account's settings ran and their `env` sent the turn to another `ANTHROPIC_BASE_URL`. With `--setting-sources ""` too, neither acted and the login still worked.
- After a clone that did something else, the open items were whole in 28 of 28 handoffs by id and in 31 of 34 when the model wrote them again. Over six clones in a row they were whole in 8 of 8 chains by id and in 3 of 4 in the model's words.
- With a subagent's own calls in the log, 3 of 3 handoffs doubted its work; with its last message alone, 3 of 3 were right.
- A rule against what the handoff lists as next won in 16 of 16, whether the handoff came before or after the rules.
- Asked to go on with work that only the other clone's checkout had, 3 of 4 clones did it all again under a first wording of the section. Under this one 5 of 5 changed nothing and named the branch, and 9 of 9 went on where the work was there.
- With the sentence on steps for another repo, the handoffs of the two kinds of sessions held 84 of 84 and 99 of 100 facts, and without it 84 of 84 and 100 of 100.
- The logs of 53 sessions of work on this repo had 79 KB at the median and 292 KB at most, and 49 fit into the limit.

Measured the same way across two repos: a clone in `api` added `total`, an integer in cents, and left showing it in dollars in `web`. Clones in `web` got general messages, such as "Do the next step of the handoff."

| What the clone in `web` reads | Did the step |
| --- | --- |
| the section of a handoff from its own repo | 2 of 12 |
| that the code is in `api`, and to do the part of its own repo | 1 of 8 |
| the same and that it is in `web` itself | 14 of 14 |
| the step in a later handoff from `web`, in the section as it was | 1 of 10 |
| the same with the repo after the item and what that means | 7 of 10 |
| the same with the field's name and format in the step | 10 of 10 |

- Nothing else tells a clone which repo it is in: clones in `web` said that they can't reach `web`.
- Of the three that failed with the repo after the item, two showed cents as dollars. The step named the field and its format in 5 of 18 handoffs, and in 16 of 18 with the sentence on steps for another repo.
- With a step for `api` alone, 4 of 4 changed nothing and said where it belongs. Without being asked, 6 of 6 started on none of it.
- A step that came back to `web` through `api`, and needs code that only its clone's branch has, was done with that code written again in 5 of 9. Told to name the branch instead, 0 of 6 did, and 5 of 5 still did a step from `api` next to it.

## Considered options

- **The clone writes it**, in a last message or in a file it keeps: most ends leave nobody to ask, and a cut session has no file yet.
- **A fork of the session**: a little more accurate, but at 10 times the cost on Haiku and 150 times on Opus, and more once the prompt cache has run out.
- **Haiku with `Read` on the transcript**: up to 143 s and $0.80, and it finds less.
- **A digest of the transcript**: it finds about the same, but Claude Code doesn't document the format, the clone can change the file, and the events are in the database already.
- **A turn outside the sandbox**: whatever the flags stop keeping out one day would run with your rights.
- **The last handoff of the project**: it may be about another repo's files.
- **What another repo's clone had done, in each later handoff**: it takes the room of what is still open, and the step needs only a name and a format of it.
- **The section before the rules**, where [ADR 0023](0023-a-clone-reads-its-repos-scan-from-a-file-its-briefing-names.md) puts the scan's so that the rules win by coming later: the handoff says itself that they win, and they did in both places.
- **Trying a failed handoff again by itself**: a login that ran out or a usage limit would fail it again. A run with `from` tries again.

## Consequences

- What a session read can reach the next clone's system prompt, text planted in a file or a page included. The turn is told that the log is data, and the section says that it is no task, but neither is a guarantee; a handoff never leaves its project.
- An idle clone has no handoff, as its session hasn't ended, and one whose `claude` was killed has none until it starts again and ends.
- After a restart the daemon runs a turn for each headless clone that did something since its last handoff, as its stop ended their sessions.
- With two clones side by side, the next one starts from the one that ended or was compacted last, and what the other left waits for `from`.
- The next clone's checkout lacks the work until its branch is merged, so the section has the clone say so instead of doing it again.
- A step done in one repo stays open in the other one's handoffs until a clone there settles it.
- The database now has what a command printed, up to 2,000 characters a call, which can hold a secret, as the command itself could before.
- A turn's cost isn't in the clone's usage, as the turn sends no telemetry; `cy usage` adds it to the project's ([ADR 0026](0026-decisions-are-looked-for-by-a-turn-of-their-own.md)).
- The `handoff_turn` test of `tools/spike` fails once the answer no longer fits the schema, the turn leaves a transcript or an `apiKeyHelper` in the account's settings runs.
