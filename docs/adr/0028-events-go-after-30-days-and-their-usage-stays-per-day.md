# Events go after 30 days and their usage stays per day

At its start and then every 24 hours the daemon drops the hook events and the telemetry of the days before the last 30, or as many as `[retention] days` in `node.toml` says; 0 keeps them for good. The tokens and the cost of the model requests it drops go into `usage_day`, a sum per session and UTC day, in the transaction that drops them. So `cy clones`, `cy clone show` and `cy usage` count what they did before, while `cy usage tools` covers only the calls that are kept.

**Whole days.** Only a day that is over goes, so a record stays for 30 to 31 days. A sum has no hours, so a day counts whole when the period of `cy usage` starts in it. `usage_day` is only appended to, as the tables it takes over from: a day whose requests go in several transactions, or that gets a late one, has several rows, and every read adds them up.

**What stays longer.** Handoffs ([ADR 0024](0024-a-handoff-is-written-by-a-turn-of-its-own.md)) and searches for decisions ([ADR 0026](0026-decisions-are-looked-for-by-a-turn-of-their-own.md)) read a clone's hook events since the last one that was written or done, and become due only when a session ends or is about to be compacted. So an event goes only when nothing will read it any more:

- a clone that is `stopped` or `done` and has neither due loses all its old events;
- any other loses those up to its last written handoff or its last search that is done, whichever is earlier, and none while it lacks one of them;
- the event that a handoff or a search is about stays for good, as they take its session and its time from it.

**In parts.** One transaction drops at most 1,000 rows of each table, and the database's other work gets its turn in between.

## Measured

With SQLite 3.54.1, and 3.45.1 for the sizes and the single statement, on a made-up node with 120 days of 10 clones, 1,000 model requests and 2,000 hook events of about 1 KB a day:

| 30 days of | Size |
| --- | --- |
| hook events | 100 MB |
| model requests | 10 MB |
| tool results and decisions | 16 MB |

- Dropping 90 of the 120 days in one statement took 1.3 s for the hook events alone and wrote 301 MB to the WAL. In parts it took 2.6 s for all tables, at most 32 ms for one, with a WAL of 5.5 MB.
- While a daemon dropped 444,800 rows, `cy ping` took at most 4 ms and `cy clones` with its 1,200 clones at most 0.43 s, and each printed the same totals as before.
- A look for old rows that finds none took 32 ms without an index on their time.
- The usage of the 1,200 clones took 100 s with a `LEFT JOIN` on the `UNION ALL` of the requests and the daily sums, as SQLite builds that union again for each clone. A `UNION ALL` of one join per table took 60 ms.
- On 400 random histories of six clones, every due turn, and the next one of every clone that hasn't ended, read the same events after a drop. Had only those of due turns been kept, some turn would have read less in 337.

## Considered options

- **Keeping the model requests for good**: no table for the sums, but about 120 MB a year on the node above, all of which `cy usage` reads.
- **Keeping only what a due handoff or search reads**: a clone that was idle for five weeks would lose the start of its session before anything reads it.
- **Keeping what a failed one read as well**: a failed handoff that nobody asks for again would keep its events for good.
- **A sum per hour**: exact to the hour for old periods, for up to 24 times the rows.
- **One row for each session and day, updated**: the table would be an entity, and each update a row in the change log of [ADR 0008](0008-entity-change-log.md).
- **A limit on the size of the database**: it says nothing about how far back `cy usage tools` goes.

## Consequences

- A clone that nobody ends and that never compacts keeps its events. Once it has ended and handed off, they go.
- A failed handoff or search of a clone that has ended can be tried again only while its events are kept.
- The file doesn't shrink, as SQLite takes the freed pages for new rows.
- A copy in `backups/` keeps every row it had, and nothing removes it.
- On a node whose clock runs ahead, events go too early; their usage stays.
- Sync will have to read a row before it goes. `AUTOINCREMENT` gives no `seq` twice, so its cursor stays valid.
