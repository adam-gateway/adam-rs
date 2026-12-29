# The context erase entry

A message that activates `context-erase/v1` and carries `metadata[URI] = {"op": "erase"}` has the agent erase the context its
`contextId` names. It starts no run. The answer is a `completed` task with a `context-erase` artifact, whose data is
`{"erased": n}`: how many tasks went, those of helpers included. Served with `A2A_CONTEXT_ERASE=true`, off by default.

```mermaid
sequenceDiagram
  participant C as client
  participant B as submit (adam-a2a-runtime/src/backend.rs)
  participant E as call (src/context_erase.rs)
  participant R as Runtime::erase_conversation (adam-runtime/src/erase.rs)
  participant S as Store
  participant F as ConversationFiles
  participant L as ConversationMemory
  C->>B: message, contextId, metadata[context-erase/v1]
  alt A2A_CONTEXT_ERASE is off
    B-->>C: invalid params
  end
  B->>E: the caller, and the person if one is verified
  E->>R: the caller's conversation
  R->>S: its runs, then the runs they started
  alt a run names another person
    R-->>E: refused, nothing touched
    E-->>C: invalid params
  end
  R->>S: cancel the open ones
  alt a worker still holds one after 5 s
    R-->>E: contended
    E-->>C: unavailable, send again
  end
  opt the process holds the agent's files
    R->>F: erase, every run
    alt the files cannot be erased
      F-->>R: error
      R-->>E: contended, no run went
      E-->>C: unavailable, send again
    end
  end
  R->>S: erase_runs, the deepest helpers first
  opt the process holds the agent's lessons (L1)
    R->>L: forget what was learned in the conversation, also when no run was left
    alt a lesson cannot be deleted
      L-->>R: error
      R-->>E: contended, the runs have gone
      E-->>C: unavailable, send again
    end
  end
  E-->>C: completed task, {"erased": n}
```

```mermaid
stateDiagram-v2
  [*] --> Kept
  Kept --> Cancelling: a call by its owner
  Kept --> Kept: another caller or person
  Cancelling --> Cancelling: a worker still holds a task
  Cancelling --> Erased: no task is open or held
  Erased --> Erased: a repeat answers 0
```

- **What goes:** the tasks of the context, waiting ones too, the runs of its helpers, their journals, transcripts and push
  configurations, and the files no other task names. In a coder also its [workspaces](../coder-agent/kept-files.md), with work
  that was never pushed, when the process that answers holds them (the `all` role; a control plane of its own does not).
- **Lessons go too:** the attempts of the agent's [self-improvement memory](../memory-v1.md) (L1) that were made in the
  conversation or by its helpers, in every scope. What other conversations tried at the same problem stays. They go also when
  the store already forgot the tasks (`RUN_RETENTION_DAYS`), and with `SI_MEMORY_STORE=database` also after `SI_MEMORY=off`.
  With no task left, no person can be checked: the caller alone vouches for the context.
- **Only the caller's own.** The caller is a part of the stored conversation's name. The context of another caller is never
  found, so the answer is 0, as for one that does not exist. The anonymous caller is refused.
- **Only the person's own**, where `PERSON_MODE` is on. A task that names a verified person goes for that person, or for a member
  of the project it was asked in. Another person is refused, and so is a call that names nobody.
- **Safe to send again**, and meant to be: after `unavailable`, or when the answer was lost.
- **What stays:** the shared lessons (L2, only with `MEMORY_URL`), which were judged over several conversations,
  [schedules](schedules.md) and the contexts they fire in, what was pushed
  to a remote, work a helper did in another context, exports, logs, the model gateway's own records, and backups.
- Refused with `invalid params`: a task id, no `contextId`, another `op`, and any other member.
