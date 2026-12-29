# SQLite store: concurrency

Every call runs on a blocking thread (`spawn_blocking`) and takes the one connection behind an awaited
`tokio::sync::Mutex` (ADR 0101), so the async runtime never waits on the file. One process has one writer.

A call that must wait for the connection waits in a task of its own. The lock is fair, so a waiting call that nobody polls
would stop every later call. A caller may do that: an agent's early tool call stops being polled while its turn is
written. Dropping a call that waits still means it never runs.

- A one-statement call (headless commit, create, claim, lease call, journal append) is atomic by itself.
- A commit that writes body rows or blob references, and a purge, is one `BEGIN IMMEDIATE` transaction of two or three
  statements. The blob references go **after** the compare-and-set, so a refused commit rolls back whole and answers
  its own error. A commit to a missing run is `NotFound`, not a foreign-key error.

SQLite has no `FOR UPDATE SKIP LOCKED`. One writer process does not need it.
