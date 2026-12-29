# cloneyard-store

A SQLite database on a thread of its own: the node's `cloneyard.db`, and any other file that takes the same migrations, such as one per Restricted project.

## Scope

- `Store::open`: opens or creates the file in WAL mode with foreign keys on, and migrates it to the latest schema.
- A `VACUUM INTO` copy in `backups/` beside the file, before new migrations run on a database that has a schema.
- A refusal to open a database whose schema is newer than the binary, which points at `backups/`.
- The tables `meta`, `change_log`, `project`, `repo`, `repo_path`, `repo_scan`, `rules`, `property`, `account`, `account_dir`, `clone`, `session`, `hook_event`, `handoff`, `decision`, `decision_search`, `own_turn`, `api_request`, `api_error`, `tool_result` and `tool_decision`, in `migrations/`.
- The node id, created the first time it is asked for.
- Projects with their repos and the repos' paths and remotes on a node; a new project, with its repo and its path when it has one, goes in one transaction, as does a repo added to a project with its path. A path or remote another repo has is refused, and so is a repo name its project has; `set_repo_remote` gives a repo without one its remote.
- The last scan of a repo, as JSON, under its remote or, for a repo without one, with the repo: `keep_scan` replaces the one kept before in its row, in one transaction, and `last_scan` reads a repo's by its remote or else its id.
- Rules, a row per layer: a project's, a repo's, or with neither the profile's, of which there is one. `rules` reads the layers asked for by the names of a project and its repo, with an empty text for a layer without a row, and `set_rules` writes one through the change log, an insert the first time and an update afterwards; both refuse a project or repo they don't know.
- Properties, a row per layer and key, with the text of a text key and a JSON array for a list key: `properties` reads the rows of the layers asked for, `set_property` writes one through the change log, an insert the first time and an update afterwards, and `unset_property` deletes it, if the layer has it; all three refuse a project or repo they don't know.
- Accounts with their directories on a node; a new account and its directory go in one transaction.
- Clones with their sessions and whether they run without the sandbox, which migration `0006` sets for the clones before it: a new clone gets the node's next handle from a counter in `meta`, which never gives a number twice, and goes in one transaction with its first session; a session another clone has is an error; `start_turn` sets an `idle` or `error` clone to `working` and gives the state of any other, so of two messages at once only one starts a turn; `cut_turn` sets a clone in a turn, `working` or `blocked`, to `error`, and `cut_turns` every such clone of a node but those it is told to keep; `set_terminal_state` gives a clone the state its terminal reported, without a reason and over `error` too, unless it has ended.
- Hook events of clones, only ever appended, with a `seq` cursor and, from migration `0009`, the id and the command or path of a tool call: one goes in one transaction with its session when that is new and the state it gives a headless clone, while one that is `error` or has ended keeps its state, and an interactive one takes its state from its terminal alone. An event of an unknown clone or with another clone's session is refused, and a spool file the clone's events already have adds nothing.
- Decisions of a project, numbered per project and node, whose text never changes: `add_decision` and `supersede_decision` add one that holds, `propose_decision` one that a clone's spool brought, once per file, `accept_decision` and `reject_decision` settle one, and `decisions` lists them. Each change goes through the change log, and two decisions never hold in place of one.
- Handoffs of clones, each due from the hook event of a session's end or compaction, in one transaction with it: `due_handoff` gives the newest due one with the handoff before it and the clone's events since the clone's own last one, `end_handoff` records what became of it and skips the clone's older due ones once it is written, `retry_handoff` makes a failed one due again, and `last_handoff` gives the last one of a clone or a repo, by the time of its event. A clone keeps the one it started with, which `starting_handoff` gives.
- Searches for decisions in the sessions of clones, each due from the same events as a handoff: `due_search` gives the newest due one that can start, once its clone's handoff has ended and no clone of the account is in a turn, with the clone's events since its last search that is done and the project's decisions, `end_search` records what became of it, adds what it found as proposed and skips the clone's older ones, and `retry_searches` makes a project's failed ones due again and gives the clones that have one due.
- What the turns that write handoffs and look for decisions used, only ever appended, a row for each turn in one transaction with its end.
- Telemetry records of clones, only ever appended: one export goes in one transaction with each session that is new, a request or tool call the clone already has adds nothing, and a record with another clone's session is refused alone. A clone and each of its sessions sum the usage of their requests.
- The tool calls of a node's clones since a point in time, of one project or all, each joined to its hook by `tool_use_id` and counted per tool and the start of its command or its path in the checkout: the calls, the average result in tokens, the errors, the retries after an error and the denials.
- The usage of each project since a point in time: that of its clones' requests, of its handoffs and of its searches.
- One write path for entity tables, which adds a `change_log` row for each entity a transaction changes, with the node id and an HLC timestamp that never goes back; an update logs the key and the fields it set, and a delete the key.

## Out of scope

- Where the files live and the locks around them, which the daemon owns.
- SQL anywhere else: each feature adds the methods it needs to this crate.
- Reading and trimming `change_log`, down migrations and backup rotation.

[ADR 0003](../../docs/adr/0003-sqlite-via-rusqlite.md) explains rusqlite on a dedicated thread, [ADR 0004](../../docs/adr/0004-restricted-project-database-file.md) the file per Restricted project, [ADR 0008](../../docs/adr/0008-entity-change-log.md) the change log, [ADR 0010](../../docs/adr/0010-clone-ids-and-handles.md) the handles of clones, and [ADR 0022](../../docs/adr/0022-properties-are-typed-keys-one-row-per-layer.md) the rows of properties.
