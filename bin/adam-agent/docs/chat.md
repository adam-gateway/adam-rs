# Talk to a running agent

`adam-agent chat` is a client in the terminal. It calls the standard A2A binding, so the agent needs `A2A_BINDINGS=standard`.

```sh
adam-agent chat                       # a conversation
adam-agent chat "What can you do?"    # one answer, then exit
```

| Setting | Meaning | Default |
|---|---|---|
| `--url`, `ADAM_AGENT_URL` | the agent's address: `https`, or `http` on this machine | `http://127.0.0.1:8080` |
| `ADAM_AGENT_TOKEN` | the token to show | the first of `A2A_BEARER_TOKENS` |
| `--files` | where files the agent sends are kept. A file never replaces another | `files` |

In a conversation, `/new` starts another one and `/quit` leaves. Ctrl-C stops the task that runs.

- When the connection breaks, it looks for the task again for a minute, so a restart of the agent does not end it.
- Control characters in what the agent says are dropped.
- Exit codes: 0, 1 when the task or the connection failed, 64 for a wrong command line.

Back to [adam-agent](../README.md).
