# A removed project or repo keeps its row and gives up its name

`project.remove` and `repo.remove`, which `cy project rm` and `cy repo rm` call, delete what belongs to a project or a repo: its rules, properties, decisions and scans, in one transaction, and then the files in `briefings/` that its clones read them from. The change log has each of them as a `delete`. The row of the project and of each repo stays, since their clones, and through them their usage, lead to it. It takes its id as its `name`, keeps the old one in `removed_name` and loses its path and remote, so the same name, path and remote can be added again. The repo's own directory isn't touched.

**Only without clones.** A project or a repo is refused while one of its clones is still on the list, also one that has ended, and the error names them. Checking for work that is nowhere else is up to `clone.remove` ([ADR 0027](0027-a-removed-clone-keeps-its-row-and-loses-its-files.md)).

**Usage by name.** `cy usage` groups by the name a project has or had, so a removed `shop` and a new one are one row, and `--project shop` goes on working.

**Turns that are due.** The handoffs ([ADR 0024](0024-a-handoff-is-written-by-a-turn-of-its-own.md)) and the searches for decisions ([ADR 0026](0026-decisions-are-looked-for-by-a-turn-of-their-own.md)) that its clones have due or failed become `skipped`, so no turn is paid for what is gone. One that runs during the removal still counts in `cy usage`, and its result is dropped. A clone that was about to start there is refused, as its row is added in a transaction that looks at the repo again.

**Numbers.** `last_decision` of a removed repo is the highest number among its decisions, and the project's next decision is numbered above it, as a clone may still name the old one.

**Asking first.** With `dry_run` the methods return what would go and write nothing. `cy` prints that and asks, and the same method then removes it.

A daemon that was cut between the transaction and the files deletes the rest at its next start.

## Measured

With SQLite 3.45.1, on a database from the migrations up to 0019 with a removed clone in the project:

| | |
| --- | --- |
| Deleting the row of the project or the repo | `FOREIGN KEY constraint failed` |
| Adding a second `shop` while the first row has its name | `UNIQUE constraint failed: project.name` |
| `name` set to null | `NOT NULL constraint failed` |
| Rebuilding `project` with an index that is unique among those not removed, with foreign keys on or deferred | `FOREIGN KEY constraint failed` |
| The same with foreign keys off | works |
| A column for the old name, and the id as the name | works, and `foreign_key_check` finds nothing |

- Deleting decisions oldest first fails on `supersedes`, so they go newest first.
- With 1,200 clones and 120,000 model requests, `cy usage` took 345 ms grouped by name and 347 ms by id.
- Removing a project with 2,000 decisions took 15 ms.

## Considered options

- **Deleting the rows**: the clones, sessions, telemetry and handoffs that lead to them would have to go too, and with them the usage.
- **Both tables rebuilt with an index that leaves removed rows out**: it needs foreign keys off for the migration, to keep a name in `name` that no lookup wants.
- **A `removed_at` as well**: nothing would read the time, and the change log has it.
- **A row of its own for each removed project in `cy usage`**: two rows called `shop`, which `--project` can't tell apart.
- **Running the due turns first**: a removal would wait for the account and pay for a handoff that no clone starts from.
- **`--force` that takes the clones along**: it would skip the check for unsaved work, or repeat it for several clones at once.

## Consequences

- A repo that is added again is a new one, so its first clone starts without a handoff, and a removal followed by an add is how a repo moves to another project, without its rules, properties and decisions.
- A decision for the whole project that was said in a clone of a removed repo and not found yet is lost.
- The handoffs, sessions and hook events of its clones stay in the database, the events until their age takes them ([ADR 0028](0028-events-go-after-30-days-and-their-usage-stays-per-day.md)). Those of a removed project can't be reached any more. The copies in `backups/` keep everything.
- The sandbox hides the directories of the repos on the node from clones, so a clone that starts after the removal can read that of a removed one.
- A running clone of another repo can read the removed repo's decisions in `decisions.jsonl` until the next clone of the project starts.
- A query that lists projects or repos has to leave out those with a `removed_name`, or it shows an id as a name.
