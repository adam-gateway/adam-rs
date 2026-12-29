# The files a conversation keeps

A run is one task of a conversation. Its workspace holds repository checkouts and scratch projects. In its first step, the
next task takes over every checkout and project of the conversation that belongs to the same person, with uncommitted
changes and what git ignores (installed packages, build output). It also inherits the repositories the conversation was
granted, unless another agent asked for the task.

`prepare_workspace` then brings a checkout up to date: it starts from the branch asked for, or from the base branch. A
checkout with work no remote has is left as it is, and the result says so.

What stays between two tasks (`crates/adam-coder/src/janitor.rs`):

| `WORKSPACE_IDLE_DAYS` | A finished run's workspace |
|---|---|
| `0` (default) | goes once its work is pushed; a scratch project stays |
| a number | waits until the conversation had no task for that many days |
| `never` | stays until the conversation is erased, also after the store forgot the run |

- After those days, `WORKSPACE_IDLE_REMOVES` decides: `pushed` spares a workspace with unpushed work, `all` removes it with
  its local branches. **`all` deletes work that exists nowhere else.**
- While less than `WORKSPACE_MIN_FREE_PERCENT` of the disk is free, waiting workspaces go early, the longest quiet first.
  Unpushed work, a conversation with an open task, and `never` are spared.
- Files in a folder whose git data is broken or gone count as unpushed work.
- A run the store forgot (`RUN_RETENTION_DAYS`) waits as long, counted from when its directory last changed.
- A run with no conversation, and a helper's session, always follow the first row.
- A process that is scaled to zero sweeps when it starts again.
- Erasing the conversation ([context erase](../extensions/context-erase.md)) removes its workspaces, local branches, kept
  output, images and notes at once.
