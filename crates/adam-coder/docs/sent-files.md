# A reply that names a file nobody got

A file reaches the person only through a tool that hands it over, `share_file` first of all. A model sometimes writes an
archive, says "it is attached", and never calls the tool. The coder looks for that when a turn ends
(`src/sent_files.rs`).

```mermaid
sequenceDiagram
    participant M as Model
    participant C as CoderAgent (src/agent.rs)
    participant P as Person
    M->>C: "It is attached as site.zip"
    C->>C: claims_a_file: no file went out
    C->>M: SEND_OR_SAY, once
    alt it shares the file
        M->>C: share_file, then one line
        C-->>P: the reply, the file and the line
    else nothing goes out, whatever it says
        M->>C: one line
        C-->>P: the reply, the line and "No file was sent with this answer."
    end
```

```mermaid
stateDiagram-v2
    [*] --> Read: the turn ends
    Read --> Ended: no claim, or the file went out
    Read --> Held: a claim and no file
    Held --> Ended: one more model turn
    Held --> Held: never a second time
    Ended --> [*]
```

- **What counts as a claim:** words such as "attached" or "download" in English, German, French, Spanish or Portuguese,
  and the name of a file. A sentence that says "not", or that speaks of the person's own file or a pull request, is none.
- **What counts as sent:** a tool answered `Shared ...` since the person's last message, or earlier for a file of that name.
- **The limit:** a claim in other words is not seen. A wrong guess costs one model turn: the model answers `OK`, and the
  reply stays as it was.
- **Not covered:** one of several named files that did not go out, and a file that `share_file` handed over and the orchestrator then could not keep.
